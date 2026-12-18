import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import PlexWatchlistAccountCard from '@/components/account/PlexWatchlistAccountCard.vue';
import RequestsView from '@/views/activity/RequestsView.vue';
import DashboardView from '@/views/dashboard/DashboardView.vue';
import RequestsSettingsView from '@/views/settings/RequestsSettingsView.vue';
import { useAuthStore } from '@/stores/auth';

const mockGetRequestOptions = vi.fn();
const mockCreateRequest = vi.fn();
const mockListRequests = vi.fn();
const mockGetRequestsSummary = vi.fn();
const mockGetMyRequestQuota = vi.fn();
const mockApproveRequest = vi.fn();
const mockDeclineRequest = vi.fn();
const mockCancelOrDeleteRequest = vi.fn();
const mockRetryRequest = vi.fn();
const mockGetRequestSettings = vi.fn();
const mockUpdateRequestSettings = vi.fn();
const mockListRoleRequestPolicies = vi.fn();
const mockPutRoleRequestPolicy = vi.fn();
const mockListUserRequestPolicies = vi.fn();
const mockPutUserRequestPolicy = vi.fn();
const mockGetAccountRequestPreferences = vi.fn();
const mockPutAccountRequestPreferences = vi.fn();

const mockListWatchlist = vi.fn();
const mockAddWatchlistItem = vi.fn();
const mockRemoveWatchlistItem = vi.fn();
const mockSyncPlexWatchlist = vi.fn();
const mockGetAccountPlexStatus = vi.fn();
const mockStartAccountPlexLink = vi.fn();
const mockPollAccountPlexLink = vi.fn();
const mockUnlinkAccountPlex = vi.fn();

const mockGetDashboard = vi.fn();
const mockGetDiscoverShelves = vi.fn();
const mockGetWantedMissing = vi.fn();
const mockGetWantedCutoff = vi.fn();
const mockGetQueue = vi.fn();
const mockBrowseLibrary = vi.fn();
const mockListQualityProfiles = vi.fn();

vi.mock('@/api/requests', () => ({
  getRequestOptions: (...a: unknown[]) => mockGetRequestOptions(...a),
  createRequest: (...a: unknown[]) => mockCreateRequest(...a),
  listRequests: (...a: unknown[]) => mockListRequests(...a),
  getRequestsSummary: (...a: unknown[]) => mockGetRequestsSummary(...a),
  getMyRequestQuota: (...a: unknown[]) => mockGetMyRequestQuota(...a),
  approveRequest: (...a: unknown[]) => mockApproveRequest(...a),
  declineRequest: (...a: unknown[]) => mockDeclineRequest(...a),
  cancelOrDeleteRequest: (...a: unknown[]) => mockCancelOrDeleteRequest(...a),
  retryRequest: (...a: unknown[]) => mockRetryRequest(...a),
  getRequestSettings: (...a: unknown[]) => mockGetRequestSettings(...a),
  updateRequestSettings: (...a: unknown[]) => mockUpdateRequestSettings(...a),
  listRoleRequestPolicies: (...a: unknown[]) => mockListRoleRequestPolicies(...a),
  putRoleRequestPolicy: (...a: unknown[]) => mockPutRoleRequestPolicy(...a),
  listUserRequestPolicies: (...a: unknown[]) => mockListUserRequestPolicies(...a),
  putUserRequestPolicy: (...a: unknown[]) => mockPutUserRequestPolicy(...a),
  getAccountRequestPreferences: (...a: unknown[]) => mockGetAccountRequestPreferences(...a),
  putAccountRequestPreferences: (...a: unknown[]) => mockPutAccountRequestPreferences(...a),
}));

vi.mock('@/api/watchlist', () => ({
  listWatchlist: (...a: unknown[]) => mockListWatchlist(...a),
  addWatchlistItem: (...a: unknown[]) => mockAddWatchlistItem(...a),
  removeWatchlistItem: (...a: unknown[]) => mockRemoveWatchlistItem(...a),
  syncPlexWatchlist: (...a: unknown[]) => mockSyncPlexWatchlist(...a),
  getAccountPlexStatus: (...a: unknown[]) => mockGetAccountPlexStatus(...a),
  startAccountPlexLink: (...a: unknown[]) => mockStartAccountPlexLink(...a),
  pollAccountPlexLink: (...a: unknown[]) => mockPollAccountPlexLink(...a),
  unlinkAccountPlex: (...a: unknown[]) => mockUnlinkAccountPlex(...a),
}));

vi.mock('@/api/dashboard', () => ({
  getDashboard: (...a: unknown[]) => mockGetDashboard(...a),
  getDiscoverShelves: (...a: unknown[]) => mockGetDiscoverShelves(...a),
  getWantedMissing: (...a: unknown[]) => mockGetWantedMissing(...a),
  getWantedCutoff: (...a: unknown[]) => mockGetWantedCutoff(...a),
}));

vi.mock('@/api/acquisition', () => ({
  getQueue: (...a: unknown[]) => mockGetQueue(...a),
  listDownloadClients: vi.fn().mockResolvedValue([]),
  listIndexers: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/libraries', () => ({
  browseLibrary: (...a: unknown[]) => mockBrowseLibrary(...a),
  listLibraries: vi.fn().mockResolvedValue([]),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
  scanAllLibraries: vi.fn(),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: (...a: unknown[]) => mockListQualityProfiles(...a),
}));

vi.mock('@/api/system', () => ({
  getDiskSpace: vi.fn().mockResolvedValue([]),
  listSchedules: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/integrations', () => ({
  listMediaServers: vi.fn().mockResolvedValue([]),
  listNotificationChannels: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/settings', () => ({
  getMetadataSettings: vi.fn().mockResolvedValue({ has_tmdb_api_key: true }),
}));

function setRolePermissions(roles: string[], permissions: string[]) {
  const auth = useAuthStore();
  auth.principal = {
    user_id: '00000000-0000-0000-0000-000000000042',
    username: 'alice',
    email: 'alice@example.test',
    roles,
    permissions,
    read_only_mode: false,
    recycle_bin_path: null,
  };
  auth.ready = true;
}

describe('Phase 3 — Requests, Watchlist, Requester Mode & Settings Console', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();

    mockGetMyRequestQuota.mockResolvedValue({
      movie: { limit: 5, window_days: 7, used: 1, remaining: 4, unlimited: false, resets_at: null },
      tv: { limit: 2, window_days: 7, used: 0, remaining: 2, unlimited: false, resets_at: null },
      tv_quota_mode: 'series',
    });
    mockGetRequestsSummary.mockResolvedValue({
      total: 1,
      pending: 1,
      approved: 0,
      processing: 0,
      partially_available: 0,
      available: 0,
      declined: 0,
      cancelled: 0,
      failed: 0,
      my_total: 1,
      my_pending: 1,
    });
    mockListRequests.mockResolvedValue({
      items: [
        {
          id: '10',
          user_id: '00000000-0000-0000-0000-000000000042',
          username: 'alice',
          media_type: 'series',
          tmdb_id: 95396,
          tvdb_id: null,
          imdb_id: null,
          title: 'Severance',
          year: 2022,
          poster_url: null,
          quality_profile_id: '2',
          quality_profile_name: 'TV 1080p',
          target_library_id: null,
          media_item_id: null,
          version_target_id: null,
          status: 'pending',
          source: 'manual',
          monitor_future_seasons: false,
          note: 'Season 1 please',
          reviewed_by: null,
          reviewed_by_username: null,
          reviewed_at: null,
          decline_reason: null,
          failure_reason: null,
          seasons: [{ id: '1', season_number: 1, status: 'pending' }],
          created_at: '2026-12-18T10:00:00Z',
          updated_at: '2026-12-18T10:00:00Z',
        },
      ],
      page: 1,
      page_size: 25,
      total: 1,
      has_more: false,
      next_cursor: null,
    });
    mockListWatchlist.mockResolvedValue({
      items: [
        {
          media_type: 'movie',
          tmdb_id: 603,
          tvdb_id: null,
          imdb_id: 'tt0133093',
          title: 'The Matrix',
          year: 1999,
          poster_url: null,
          sources: ['local'],
          added_at: '2026-12-18T10:00:00Z',
          in_library: false,
          media_item_id: null,
          available_profile_ids: [],
          request_status: null,
          request_id: null,
        },
      ],
      page: 1,
      page_size: 20,
      total: 1,
      has_more: false,
      next_cursor: null,
    });
    mockGetDiscoverShelves.mockResolvedValue([]);
    mockBrowseLibrary.mockResolvedValue({
      items: [],
      page: 1,
      page_size: 12,
      total: 0,
      has_more: false,
      next_cursor: null,
    });
  });

  it('derives isRequesterMode vs isOperator accurately from RBAC permissions', () => {
    const auth = useAuthStore();
    setRolePermissions(['Requester'], ['library.view', 'calendar.view', 'requests.create']);
    expect(auth.isRequesterMode).toBe(true);
    expect(auth.isOperator).toBe(false);
    expect(auth.canCreateRequests).toBe(true);
    expect(auth.canManageRequests).toBe(false);

    setRolePermissions(['Admin'], ['library.view', 'library.manage', 'requests.manage', 'system.settings']);
    expect(auth.isRequesterMode).toBe(false);
    expect(auth.isOperator).toBe(true);
    expect(auth.canManageRequests).toBe(true);
  });

  it('RequestMediaModal lets a requester select seasons and submit a series request', async () => {
    setRolePermissions(['Requester'], ['library.view', 'calendar.view', 'requests.create']);
    mockGetRequestOptions.mockResolvedValue({
      requests_enabled: true,
      allow_requester_note: true,
      media_type: 'series',
      tmdb_id: 95396,
      in_library: false,
      media_item_id: null,
      profiles: [
        {
          quality_profile_id: '2',
          name: 'TV 1080p',
          auto_approve: false,
          already_available: false,
          already_requested: false,
          existing_request_status: null,
          existing_target_id: null,
        },
      ],
      seasons: [
        {
          season_number: 1,
          name: 'Season 1',
          episode_count: 9,
          air_date: '2022-02-18',
          profiles: [{ quality_profile_id: '2', status: 'unrequested', request_id: null }],
        },
        {
          season_number: 2,
          name: 'Season 2',
          episode_count: 10,
          air_date: '2025-01-17',
          profiles: [{ quality_profile_id: '2', status: 'available', request_id: null }],
        },
      ],
      quota: {
        movie: { limit: 5, window_days: 7, used: 0, remaining: 5, unlimited: false, resets_at: null },
        tv: { limit: 2, window_days: 7, used: 0, remaining: 2, unlimited: false, resets_at: null },
        tv_quota_mode: 'season',
      },
    });
    mockCreateRequest.mockResolvedValue({ id: '42', status: 'pending' });

    const wrapper = mount(RequestMediaModal, {
      props: {
        open: true,
        mediaType: 'series',
        tmdbId: 95396,
        title: 'Severance',
        year: 2022,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('TV 1080p');
    expect(wrapper.text()).toContain('S01');
    expect(wrapper.text()).toContain('S02');

    const submitBtn = wrapper.findAll('button').find((b) => b.text().includes('Submit Request'));
    expect(submitBtn).toBeDefined();
    await submitBtn!.trigger('click');
    await flushPromises();

    expect(mockCreateRequest).toHaveBeenCalledWith(
      expect.objectContaining({
        media_type: 'series',
        tmdb_id: 95396,
        quality_profile_id: '2',
        seasons: [1],
      }),
    );
  });

  it('DashboardView renders clean Requester Home without calling operator endpoints', async () => {
    setRolePermissions(['Requester'], ['library.view', 'calendar.view', 'requests.create']);
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: DashboardView },
        { path: '/requests', component: { template: '<div />' } },
        { path: '/discover', component: { template: '<div />' } },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();

    const wrapper = mount(DashboardView, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('YOUR WATCHLIST');
    expect(wrapper.text()).toContain('The Matrix');
    expect(wrapper.text()).toContain('MY RECENT REQUESTS');
    expect(wrapper.text()).toContain('Severance');
    expect(mockGetDashboard).not.toHaveBeenCalled();
    expect(mockGetWantedMissing).not.toHaveBeenCalled();
    expect(mockGetQueue).not.toHaveBeenCalled();
  });

  it('RequestsView renders Approve/Decline for managers and triggers approve API', async () => {
    setRolePermissions(['Admin'], ['library.view', 'requests.create', 'requests.manage']);
    mockApproveRequest.mockResolvedValue({ id: '10', status: 'processing' });

    const wrapper = mount(RequestsView, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Pending Approval');
    expect(wrapper.text()).toContain('Severance');

    const approveBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Approve');
    expect(approveBtn).toBeDefined();
    await approveBtn!.trigger('click');
    await flushPromises();

    expect(mockApproveRequest).toHaveBeenCalledWith('10', {});
  });

  it('RequestsSettingsView loads and saves general defaults and displays role/user tabs', async () => {
    setRolePermissions(['Admin'], ['system.settings', 'system.users', 'requests.manage']);
    mockGetRequestSettings.mockResolvedValue({
      enabled: true,
      movie_limit: 5,
      movie_window_days: 7,
      tv_limit: 3,
      tv_window_days: 7,
      tv_quota_mode: 'season',
      allow_requester_note: true,
      auto_search_on_approve: true,
      plex_watchlist_sync_enabled: false,
      plex_watchlist_sync_interval_secs: 1800,
    });
    mockUpdateRequestSettings.mockResolvedValue({ enabled: true });
    mockListQualityProfiles.mockResolvedValue([
      { id: '1', name: 'HD 1080p', media_type: 'movie' },
    ]);
    mockListRoleRequestPolicies.mockResolvedValue([
      {
        role_id: '4',
        role_name: 'Requester',
        is_system: true,
        permissions: ['library.view', 'requests.create'],
        profile_grants: [{ media_type: 'movie', quality_profile_id: '1', auto_approve: false }],
        quota: { movie_limit: 3, movie_window_days: 7, tv_limit: null, tv_window_days: null },
      },
    ]);
    mockListUserRequestPolicies.mockResolvedValue([
      {
        user_id: '00000000-0000-0000-0000-000000000042',
        username: 'alice',
        roles: ['Requester'],
        profile_overrides: [],
        quota_override: { movie_limit: null, movie_window_days: null, tv_limit: null, tv_window_days: null },
        plex_auto_request_movies: false,
        plex_auto_request_tv: false,
      },
    ]);

    const wrapper = mount(RequestsSettingsView, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Global Request Defaults');
    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(mockUpdateRequestSettings).toHaveBeenCalledWith(
      expect.objectContaining({ movie_limit: 5, tv_quota_mode: 'season' }),
    );
  });

  it('PlexWatchlistAccountCard displays status, triggers Sync Now, and updates auto-request toggles', async () => {
    setRolePermissions(['Requester'], ['library.view', 'requests.create']);
    mockGetAccountPlexStatus.mockResolvedValue({
      linked: true,
      has_token: true,
      token_stale: false,
      plex_username: 'alice_plex',
      plex_email: 'alice@plex.example',
      token_updated_at: '2026-12-18T12:00:00Z',
      last_synced_at: '2026-12-18T13:00:00Z',
      can_remove_identity: true,
    });
    mockGetAccountRequestPreferences.mockResolvedValue({
      plex_auto_request_movies: false,
      plex_auto_request_tv: false,
    });
    mockPutAccountRequestPreferences.mockResolvedValue({
      plex_auto_request_movies: true,
      plex_auto_request_tv: false,
    });
    mockGetMyRequestQuota.mockResolvedValue({
      movie: { limit: 5, window_days: 7, used: 1, remaining: 4, unlimited: false, resets_at: null },
      tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
      tv_quota_mode: 'series',
    });
    mockSyncPlexWatchlist.mockResolvedValue({
      job_id: '77',
      kind: 'plex_watchlist_sync',
      state: 'queued',
      deduplicated: false,
    });

    const wrapper = mount(PlexWatchlistAccountCard, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('alice_plex');
    expect(wrapper.text()).toContain('Connected');
    expect(wrapper.text()).toContain('4 / 5 left');

    const syncBtn = wrapper.findAll('button').find((b) => b.text().includes('Sync Now'));
    expect(syncBtn).toBeTruthy();
    await syncBtn!.trigger('click');
    await flushPromises();
    expect(mockSyncPlexWatchlist).toHaveBeenCalledTimes(1);

    const checkboxes = wrapper.findAll('input[type="checkbox"]');
    expect(checkboxes.length).toBe(2);
    await checkboxes[0]!.setValue(true);
    await flushPromises();
    expect(mockPutAccountRequestPreferences).toHaveBeenCalledWith({
      plex_auto_request_movies: true,
      plex_auto_request_tv: false,
    });
  });

  it('PlexWatchlistAccountCard surfaces Reconnect Required warning when token is stale', async () => {
    setRolePermissions(['Requester'], ['library.view', 'requests.create']);
    mockGetAccountPlexStatus.mockResolvedValue({
      linked: true,
      has_token: true,
      token_stale: true,
      plex_username: 'alice_plex',
      plex_email: null,
      token_updated_at: null,
      last_synced_at: null,
      can_remove_identity: false,
    });
    mockGetAccountRequestPreferences.mockResolvedValue({
      plex_auto_request_movies: false,
      plex_auto_request_tv: false,
    });
    mockGetMyRequestQuota.mockResolvedValue({
      movie: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
      tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
      tv_quota_mode: 'series',
    });

    const wrapper = mount(PlexWatchlistAccountCard, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Reconnect Required');
    expect(wrapper.text()).toContain('Reconnect Plex');
    expect(wrapper.text()).toContain('Disconnect');
  });
});

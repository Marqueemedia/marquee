import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import EditOrApproveRequestModal from '@/components/media/EditOrApproveRequestModal.vue';
import ProfileGrantsPicker from '@/components/settings/requests/ProfileGrantsPicker.vue';
import InviteAcceptView from '@/views/auth/InviteAcceptView.vue';
import RequestsView from '@/views/activity/RequestsView.vue';
import DashboardView from '@/views/dashboard/DashboardView.vue';
import DiscoverDetailView from '@/views/discover/DiscoverDetailView.vue';
import UsersAccessSettingsView from '@/views/settings/UsersAccessSettingsView.vue';
import { useAuthStore } from '@/stores/auth';

const mockGetRequestOptions = vi.fn();
const mockCreateRequest = vi.fn();
const mockUpdateRequest = vi.fn();
const mockBulkRequestAction = vi.fn();
const mockListRequestRequesters = vi.fn();
const mockListLibraries = vi.fn();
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
const mockListInvites = vi.fn();
const mockCreateInvite = vi.fn();
const mockRevokeInvite = vi.fn();
const mockPreviewInvite = vi.fn();
const mockAcceptLocalInvite = vi.fn();
const mockStartPlexInvite = vi.fn();
const mockPollPlexInvite = vi.fn();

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
const mockGetDiscoverDetail = vi.fn();
const mockGetWantedMissing = vi.fn();
const mockGetWantedCutoff = vi.fn();
const mockGetQueue = vi.fn();
const mockBrowseLibrary = vi.fn();
const mockListQualityProfiles = vi.fn();

vi.mock('@/api/requests', () => ({
  getRequestOptions: (...a: unknown[]) => mockGetRequestOptions(...a),
  createRequest: (...a: unknown[]) => mockCreateRequest(...a),
  updateRequest: (...a: unknown[]) => mockUpdateRequest(...a),
  bulkRequestAction: (...a: unknown[]) => mockBulkRequestAction(...a),
  listRequestRequesters: (...a: unknown[]) => mockListRequestRequesters(...a),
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
  getInviteEmailStatus: vi.fn().mockResolvedValue({
    smtp_configured: false,
    public_url_configured: false,
    public_url: null,
  }),
  listInvites: (...a: unknown[]) => mockListInvites(...a),
  createInvite: (...a: unknown[]) => mockCreateInvite(...a),
  revokeInvite: (...a: unknown[]) => mockRevokeInvite(...a),
}));

vi.mock('@/api/auth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/auth')>();
  return {
    ...actual,
    previewInvite: (...a: unknown[]) => mockPreviewInvite(...a),
    acceptLocalInvite: (...a: unknown[]) => mockAcceptLocalInvite(...a),
    startPlexInvite: (...a: unknown[]) => mockStartPlexInvite(...a),
    pollPlexInvite: (...a: unknown[]) => mockPollPlexInvite(...a),
  };
});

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
  getDiscoverDetail: (...a: unknown[]) => mockGetDiscoverDetail(...a),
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
  listLibraries: (...a: unknown[]) => mockListLibraries(...a),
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
  getEmailSettings: vi.fn().mockResolvedValue({
    enabled: false,
    host: '',
    port: 587,
    encryption: 'start_tls',
    from_address: '',
    from_name: 'Marquee',
    reply_to: null,
    allow_insecure_tls: false,
    has_username: false,
    has_password: false,
    public_url_configured: false,
    is_configured: false,
  }),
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

    mockListRequestRequesters.mockResolvedValue([]);
    mockListLibraries.mockResolvedValue([]);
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

  it('UsersAccessSettingsView renders Request Defaults tab and requester moderator Users tab', async () => {
    setRolePermissions(['Moderator'], ['requests.manage', 'system.settings']);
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
        is_system: false,
        permissions: ['library.view', 'requests.create'],
        profile_grants: [{ media_type: 'movie', quality_profile_id: '1', auto_approve: false }],
        quota: { movie_limit: 3, movie_window_days: 7, tv_limit: null, tv_window_days: null },
      },
    ]);
    mockListUserRequestPolicies.mockResolvedValue([
      {
        user_id: '00000000-0000-0000-0000-000000000042',
        username: 'alice',
        email: 'alice@example.test',
        disabled: false,
        role_ids: ['4'],
        roles: ['Requester'],
        auth_providers: ['plex'],
        plex_watchlist_connected: true,
        plex_token_stale: false,
        profile_overrides: [],
        quota_override: { movie_limit: null, movie_window_days: null, tv_limit: null, tv_window_days: null },
        quota_usage: {
          movie: { limit: 3, window_days: 7, used: 1, remaining: 2, unlimited: false, resets_at: null },
          tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
          tv_quota_mode: 'season',
        },
        plex_auto_request_movies: false,
        plex_auto_request_tv: false,
      },
    ]);
    mockListInvites.mockResolvedValue([]);

    const wrapper = mount(UsersAccessSettingsView, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    // Default tab is Users showing enriched requester roster + Plex Watchlist pill + live quota
    expect(wrapper.text()).toContain('alice');
    expect(wrapper.text()).toContain('Plex Watchlist');
    expect(wrapper.text()).toContain('Movies: 1/3 (7d)');
    expect(wrapper.text()).toContain('Invites');

    // Switch to Request Defaults tab and submit global defaults
    const defaultsTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Request Defaults'));
    expect(defaultsTab).toBeTruthy();
    await defaultsTab!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Global Request Defaults');
    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(mockUpdateRequestSettings).toHaveBeenCalledWith(
      expect.objectContaining({ movie_limit: 5, tv_quota_mode: 'season' }),
    );
  });

  it('UsersAccessSettingsView hides Admin users for requests.manage-only moderators and prevents role changes in Edit Access', async () => {
    setRolePermissions(['Moderator'], ['system.settings', 'requests.manage']);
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
    mockListQualityProfiles.mockResolvedValue([
      { id: '1', name: 'HD 1080p', media_type: 'movie' },
    ]);
    mockListRoleRequestPolicies.mockResolvedValue([
      {
        role_id: '1',
        role_name: 'Admin',
        is_system: true,
        permissions: ['system.settings', 'system.users', 'requests.create', 'requests.manage'],
        profile_grants: [],
        quota: { movie_limit: null, movie_window_days: null, tv_limit: null, tv_window_days: null },
      },
      {
        role_id: '4',
        role_name: 'Requester',
        is_system: false,
        permissions: ['library.view', 'requests.create'],
        profile_grants: [{ media_type: 'movie', quality_profile_id: '1', auto_approve: false }],
        quota: { movie_limit: 3, movie_window_days: 7, tv_limit: null, tv_window_days: null },
      },
    ]);
    mockListUserRequestPolicies.mockResolvedValue([
      {
        user_id: '00000000-0000-0000-0000-000000000001',
        username: 'boss_admin',
        email: 'admin@example.test',
        disabled: false,
        role_ids: ['1'],
        roles: ['Admin'],
        auth_providers: ['local'],
        plex_watchlist_connected: false,
        plex_token_stale: false,
        profile_overrides: [],
        quota_override: { movie_limit: null, movie_window_days: null, tv_limit: null, tv_window_days: null },
        quota_usage: {
          movie: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
          tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
          tv_quota_mode: 'season',
        },
        plex_auto_request_movies: false,
        plex_auto_request_tv: false,
      },
      {
        user_id: '00000000-0000-0000-0000-000000000042',
        username: 'alice',
        email: 'alice@example.test',
        disabled: false,
        role_ids: ['4'],
        roles: ['Requester'],
        auth_providers: ['plex'],
        plex_watchlist_connected: true,
        plex_token_stale: false,
        profile_overrides: [],
        quota_override: { movie_limit: null, movie_window_days: null, tv_limit: null, tv_window_days: null },
        quota_usage: {
          movie: { limit: 3, window_days: 7, used: 1, remaining: 2, unlimited: false, resets_at: null },
          tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
          tv_quota_mode: 'season',
        },
        plex_auto_request_movies: false,
        plex_auto_request_tv: false,
      },
    ]);
    mockListInvites.mockResolvedValue([]);

    const wrapper = mount(UsersAccessSettingsView, {
      global: {
        plugins: [i18n],
        stubs: { RouterLink: { template: '<a><slot /></a>' }, teleport: true },
      },
    });
    await flushPromises();

    // Admin account is excluded from requester roster; requester user is visible
    expect(wrapper.text()).toContain('alice');
    expect(wrapper.text()).not.toContain('boss_admin');
    expect(wrapper.text()).toContain('1 admin / staff account is managed by instance administrators');

    // Open Edit Access for alice — must NOT have a role <select> and must NOT show "Movie Days"
    const editBtn = wrapper.findAll('button').find((b) => b.text().includes('Edit Access'));
    expect(editBtn).toBeTruthy();
    await editBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.findAll('select').length).toBe(0);
    expect(wrapper.text()).toContain('Manage roles');
    expect(wrapper.text()).toContain('Movie Requests');
    expect(wrapper.text()).toContain('TV Requests');
    expect(wrapper.text()).not.toContain('Movie Days');
    expect(wrapper.text()).not.toContain('TV Days');
  });

  it('ProfileGrantsPicker ticks profiles, toggles auto-approve, and computes deny/grant overrides', async () => {
    const wrapper = mount(ProfileGrantsPicker, {
      props: {
        mode: 'user',
        profiles: [
          { id: '1', name: 'HD-1080p', media_type: 'movie' } as never,
          { id: '2', name: '4K Remux', media_type: 'movie' } as never,
        ],
        inheritedGrants: [{ media_type: 'movie', quality_profile_id: '1', auto_approve: false }],
        userOverrides: [],
        roleLabel: 'Requester',
      },
    });

    expect(wrapper.text()).toContain('HD-1080p');
    await wrapper.find('button').trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('from Requester');
    const checkboxes = wrapper.findAll('input[type="checkbox"]');
    expect(checkboxes.length).toBe(2);

    // Tick 4K Remux -> emits grant override
    await checkboxes[1]!.setValue(true);
    const emittedGrants = wrapper.emitted('update:userOverrides');
    expect(emittedGrants?.[0]?.[0]).toEqual([
      { media_type: 'movie', quality_profile_id: '2', effect: 'grant', auto_approve: false },
    ]);

    // Untick inherited HD-1080p -> emits deny override
    await checkboxes[0]!.setValue(false);
    expect(emittedGrants?.[1]?.[0]).toEqual([
      { media_type: 'movie', quality_profile_id: '1', effect: 'deny', auto_approve: null },
    ]);
  });

  it('InviteAcceptView previews invite, renders Plex + local options, and handles expired links', async () => {
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div>Home</div>' } },
        { path: '/login', component: { template: '<div>Login</div>' } },
      ],
    });
    mockPreviewInvite.mockResolvedValueOnce({
      valid: true,
      status: 'active',
      label: 'Family 4K',
      role_name: 'Requester',
      allow_local: true,
      allow_plex: true,
      expires_at: null,
      remaining_uses: 1,
    });

    const wrapper = mount(InviteAcceptView, {
      props: { code: 'tok123' },
      global: { plugins: [router, i18n] },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Family 4K');
    expect(wrapper.text()).toContain('Continue with Plex');
    expect(wrapper.text()).toContain('Create Account');

    mockPreviewInvite.mockResolvedValueOnce({
      valid: false,
      status: 'expired',
      label: 'Old Link',
      role_name: 'Requester',
      allow_local: true,
      allow_plex: false,
      expires_at: '2025-01-01T00:00:00Z',
      remaining_uses: 0,
    });
    const expiredWrapper = mount(InviteAcceptView, {
      props: { code: 'oldtok' },
      global: { plugins: [router, i18n] },
    });
    await flushPromises();
    expect(expiredWrapper.text()).toContain('expired');
  });

  it('RequesterDashboardView places bookmark on top-left and navigates to hero page on poster click', async () => {
    setRolePermissions(['Requester'], ['library.view', 'calendar.view', 'requests.create']);
    mockGetDiscoverShelves.mockResolvedValue([
      {
        tmdb_id: 27205,
        media_type: 'movies',
        title: 'Inception',
        year: 2010,
        release_date: '2010-07-16',
        overview: 'A thief who steals corporate secrets through dream-sharing technology.',
        poster_url: null,
        backdrop_url: null,
        vote_average: 8.4,
        popularity: 95,
        in_library: false,
        media_item_id: null,
        in_watchlist: false,
        request_status: null,
        available_profile_ids: [],
      },
    ]);

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: DashboardView },
        { path: '/requests', component: { template: '<div />' } },
        { path: '/discover', component: { template: '<div />' } },
        { path: '/discover/:mediaType/:tmdbId', component: { template: '<div data-hero-page />' } },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();

    const wrapper = mount(DashboardView, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    // Bookmark button should be top-left so it never overlaps the top-right + Request badge.
    const bookmarkBtn = wrapper.find('button[aria-label="Add Inception to watchlist"]');
    expect(bookmarkBtn.exists()).toBe(true);
    expect(bookmarkBtn.classes()).toContain('left-1.5');
    expect(bookmarkBtn.classes()).not.toContain('right-1.5');

    // Clicking the poster card navigates to the Discover Hero page.
    const inceptionCard = wrapper.findAll('article').find((el) => el.text().includes('Inception'));
    expect(inceptionCard).toBeDefined();
    await inceptionCard!.trigger('click');
    await flushPromises();
    expect(router.currentRoute.value.fullPath).toBe('/discover/movie/27205');
  });

  it('DiscoverDetailView renders hero overview, cast & crew, and opens request modal', async () => {
    setRolePermissions(['Requester'], ['library.view', 'requests.create']);
    mockGetDiscoverDetail.mockResolvedValue({
      tmdb_id: 27205,
      media_type: 'movie',
      title: 'Inception',
      original_title: 'Inception',
      year: 2010,
      overview: 'A thief who steals corporate secrets through dream-sharing technology.',
      status: 'released',
      poster_url: null,
      backdrop_url: null,
      runtime_mins: 148,
      genres: ['Action', 'Science Fiction'],
      content_rating: 'PG-13',
      tmdb_rating: 8.4,
      tmdb_votes: 35000,
      imdb_id: 'tt1375666',
      tvdb_id: null,
      original_language: 'en',
      network_name: null,
      in_cinemas_date: '2010-07-16',
      digital_release_date: null,
      physical_release_date: null,
      collection_tmdb_id: null,
      collection_name: null,
      seasons: [],
      credits: [
        {
          tmdb_person_id: 6193,
          name: 'Leonardo DiCaprio',
          profile_url: null,
          credit_type: 'cast',
          department: 'Acting',
          job: null,
          character_name: 'Dom Cobb',
          billing_order: 0,
        },
        {
          tmdb_person_id: 525,
          name: 'Christopher Nolan',
          profile_url: null,
          credit_type: 'crew',
          department: 'Directing',
          job: 'Director',
          character_name: null,
          billing_order: 0,
        },
      ],
      in_library: false,
      media_item_id: null,
      in_watchlist: false,
      request_status: null,
      available_profile_ids: [],
    });

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div />' } },
        { path: '/discover/:mediaType/:tmdbId', component: DiscoverDetailView, props: true },
        { path: '/person/:tmdbId', component: { template: '<div />' } },
        { path: '/requests', component: { template: '<div />' } },
      ],
    });
    await router.push('/discover/movie/27205');
    await router.isReady();

    const wrapper = mount(DiscoverDetailView, {
      props: { mediaType: 'movie', tmdbId: '27205' },
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Inception');
    expect(wrapper.text()).toContain('dream-sharing technology');
    expect(wrapper.text()).toContain('Christopher Nolan');
    expect(wrapper.text()).toContain('Leonardo DiCaprio');
    expect(wrapper.text()).toContain('Dom Cobb');
    expect(wrapper.text()).toContain('Request Movie');
  });

  it('RequestMediaModal preselects Daily & Broadcast preset when options report is_daily_series=true', async () => {
    setRolePermissions(['Requester'], ['library.view', 'requests.create']);
    mockGetRequestOptions.mockResolvedValue({
      requests_enabled: true,
      allow_requester_note: false,
      media_type: 'series',
      tmdb_id: 2224,
      in_library: false,
      media_item_id: null,
      is_daily_series: true,
      profiles: [
        {
          quality_profile_id: '10',
          name: 'TV — Weekly 1080p',
          is_daily_preset: false,
          auto_approve: true,
          already_available: false,
          already_requested: false,
          existing_request_status: null,
          existing_target_id: null,
        },
        {
          quality_profile_id: '11',
          name: 'TV — Daily & Broadcast',
          is_daily_preset: true,
          auto_approve: true,
          already_available: false,
          already_requested: false,
          existing_request_status: null,
          existing_target_id: null,
        },
      ],
      seasons: [
        {
          season_number: 30,
          name: 'Season 30',
          episode_count: 120,
          air_date: '2025-01-06',
          profiles: [
            { quality_profile_id: '10', status: 'unrequested', request_id: null },
            { quality_profile_id: '11', status: 'unrequested', request_id: null },
          ],
        },
      ],
      quota: {
        movie: { limit: 5, window_days: 7, used: 0, remaining: 5, unlimited: false, resets_at: null },
        tv: { limit: 5, window_days: 7, used: 0, remaining: 5, unlimited: false, resets_at: null },
        tv_quota_mode: 'season',
      },
    });
    mockCreateRequest.mockResolvedValue({ id: '99', status: 'approved' });

    const wrapper = mount(RequestMediaModal, {
      props: {
        open: true,
        mediaType: 'series',
        tmdbId: 2224,
        title: 'The Daily Show',
        year: 1996,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const submitBtn = wrapper.findAll('button').find((b) => b.text().includes('Request'));
    expect(submitBtn).toBeDefined();
    await submitBtn!.trigger('click');
    await flushPromises();

    expect(mockCreateRequest).toHaveBeenCalledWith(
      expect.objectContaining({
        quality_profile_id: '11',
      }),
    );
  });

  it('EditOrApproveRequestModal keeps current request profile and seasons selectable and submits overrides', async () => {
    setRolePermissions(['Admin'], ['library.view', 'requests.create', 'requests.manage']);
    mockListLibraries.mockResolvedValue([
      { id: '5', name: 'TV Library', media_type: 'series' },
      { id: '6', name: 'Movie Library', media_type: 'movie' },
    ]);
    mockGetRequestOptions.mockResolvedValue({
      requests_enabled: true,
      allow_requester_note: true,
      media_type: 'series',
      tmdb_id: 4242,
      in_library: false,
      media_item_id: null,
      is_daily_series: false,
      missing_prequels: [],
      profiles: [
        {
          quality_profile_id: '10',
          name: 'TV 1080p',
          auto_approve: false,
          already_available: false,
          already_requested: true,
          existing_request_status: 'pending',
          existing_target_id: null,
        },
        {
          quality_profile_id: '20',
          name: 'TV 4K',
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
          episode_count: 10,
          air_date: '2024-01-01',
          profiles: [
            { quality_profile_id: '10', status: 'requested', request_id: '77' },
            { quality_profile_id: '20', status: 'unrequested', request_id: null },
          ],
        },
        {
          season_number: 2,
          name: 'Season 2',
          episode_count: 8,
          air_date: '2025-01-01',
          profiles: [
            { quality_profile_id: '10', status: 'unrequested', request_id: null },
            { quality_profile_id: '20', status: 'unrequested', request_id: null },
          ],
        },
      ],
      quota: {
        movie: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
        tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
        tv_quota_mode: 'series',
      },
    });
    mockApproveRequest.mockResolvedValue({ id: '77', title: 'Severance', status: 'approved' });
    mockUpdateRequest.mockResolvedValue({ id: '77', title: 'Severance', status: 'pending' });

    const req = {
      id: '77',
      user_id: 'u-1',
      username: 'alice',
      media_type: 'series' as const,
      tmdb_id: 4242,
      tvdb_id: null,
      imdb_id: null,
      title: 'Severance',
      year: 2022,
      poster_url: null,
      quality_profile_id: '10',
      quality_profile_name: 'TV 1080p',
      target_library_id: null,
      media_item_id: null,
      version_target_id: null,
      status: 'pending' as const,
      source: 'manual' as const,
      monitor_future_seasons: false,
      note: 'please add',
      reviewed_by: null,
      reviewed_by_username: null,
      reviewed_at: null,
      decline_reason: null,
      failure_reason: null,
      seasons: [{ id: '1', season_number: 1, status: 'pending' as const }],
      created_at: '2027-01-01T00:00:00Z',
      updated_at: '2027-01-01T00:00:00Z',
    };

    const approveWrapper = mount(EditOrApproveRequestModal, {
      props: { open: true, mode: 'approve', request: req },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Own S01 season button must be enabled and selected.
    const s01Btn = approveWrapper.findAll('button').find((b) => b.text().trim() === 'S01');
    expect(s01Btn).toBeDefined();
    expect(s01Btn!.attributes('disabled')).toBeUndefined();

    const submitApprove = approveWrapper
      .findAll('button')
      .find((b) => b.text().includes('Approve Request'));
    expect(submitApprove).toBeDefined();
    await submitApprove!.trigger('click');
    await flushPromises();
    expect(mockApproveRequest).toHaveBeenCalledWith(
      '77',
      expect.objectContaining({ quality_profile_id: '10', seasons: [1] }),
    );

    const editWrapper = mount(EditOrApproveRequestModal, {
      props: { open: true, mode: 'edit', request: req },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const textarea = editWrapper.find('#edit-request-note');
    await textarea.setValue('updated note');
    const saveBtn = editWrapper.findAll('button').find((b) => b.text().includes('Save Changes'));
    await saveBtn!.trigger('click');
    await flushPromises();
    expect(mockUpdateRequest).toHaveBeenCalledWith(
      '77',
      expect.objectContaining({ quality_profile_id: '10', note: 'updated note', seasons: [1] }),
    );
  });

  it('RequestsView supports title search, requester filter, and bulk approve bar', async () => {
    setRolePermissions(['Admin'], ['library.view', 'requests.create', 'requests.manage']);
    mockListRequestRequesters.mockResolvedValue([
      { user_id: 'u-alice', username: 'alice', disabled: false },
    ]);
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
      my_total: 0,
      my_pending: 0,
    });
    mockGetMyRequestQuota.mockResolvedValue({
      movie: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
      tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
      tv_quota_mode: 'series',
    });
    mockListRequests.mockResolvedValue({
      items: [
        {
          id: '501',
          user_id: 'u-alice',
          username: 'alice',
          media_type: 'movie',
          tmdb_id: 550,
          tvdb_id: null,
          imdb_id: null,
          title: 'Fight Club',
          year: 1999,
          poster_url: null,
          quality_profile_id: '1',
          quality_profile_name: '1080p',
          target_library_id: null,
          media_item_id: null,
          version_target_id: null,
          status: 'pending',
          source: 'manual',
          monitor_future_seasons: false,
          note: null,
          reviewed_by: null,
          reviewed_by_username: null,
          reviewed_at: null,
          decline_reason: null,
          failure_reason: null,
          seasons: [],
          created_at: '2027-01-01T00:00:00Z',
          updated_at: '2027-01-01T00:00:00Z',
        },
      ],
      page: 1,
      page_size: 25,
      total: 1,
      has_more: false,
      next_cursor: null,
    });
    mockBulkRequestAction.mockResolvedValue({
      action: 'approve',
      succeeded: 1,
      failed: 0,
      results: [{ request_id: '501', ok: true, status: 'approved', error: null }],
    });

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div />' } },
        { path: '/requests', component: RequestsView },
        { path: '/discover/:type/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/requests');
    await router.isReady();

    const wrapper = mount(RequestsView, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    // Verify search input exists and triggers debounced query.
    expect(wrapper.find('input[aria-label="Search requests by title"]').exists()).toBe(true);
    expect(mockListRequestRequesters).toHaveBeenCalled();

    // Select all & bulk approve.
    const selectAll = wrapper.find('input[aria-label="Select all visible requests"]');
    expect(selectAll.exists()).toBe(true);
    await selectAll.setValue(true);
    await flushPromises();

    const bulkBar = wrapper.find('[data-bulk-requests-bar]');
    expect(bulkBar.text()).toContain('1 selected');
    const bulkApproveBtn = bulkBar.findAll('button').find((b) => b.text().trim() === 'Approve');
    expect(bulkApproveBtn).toBeDefined();
    await bulkApproveBtn!.trigger('click');
    await flushPromises();

    expect(mockBulkRequestAction).toHaveBeenCalledWith({
      action: 'approve',
      request_ids: ['501'],
      decline_reason: null,
    });
  });

  it('RequestMediaModal lets managers pick a user for on_behalf_of_user_id', async () => {
    setRolePermissions(['Admin'], ['library.view', 'requests.create', 'requests.manage']);
    mockListRequestRequesters.mockResolvedValue([
      { user_id: 'u-bob', username: 'bob', disabled: false },
    ]);
    mockGetRequestOptions.mockResolvedValue({
      requests_enabled: true,
      allow_requester_note: false,
      media_type: 'movie',
      tmdb_id: 550,
      in_library: false,
      media_item_id: null,
      is_daily_series: false,
      missing_prequels: [],
      profiles: [
        {
          quality_profile_id: '10',
          name: 'HD-1080p',
          auto_approve: true,
          already_available: false,
          already_requested: false,
          existing_request_status: null,
          existing_target_id: null,
        },
      ],
      seasons: [],
      quota: {
        movie: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
        tv: { limit: 0, window_days: 7, used: 0, remaining: null, unlimited: true, resets_at: null },
        tv_quota_mode: 'series',
      },
    });
    mockCreateRequest.mockResolvedValue({ id: '900', status: 'approved' });

    const wrapper = mount(RequestMediaModal, {
      props: {
        open: true,
        mediaType: 'movie',
        tmdbId: 550,
        title: 'Fight Club',
        year: 1999,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(mockListRequestRequesters).toHaveBeenCalled();
    expect(wrapper.text()).toContain('Request on behalf of');
    const vm = wrapper.vm as unknown as { onBehalfOfUserId: string };
    // Simulate choosing bob via component binding (Reka UI Select portal is stubbed in jsdom).
    wrapper.findComponent({ name: 'UiSelect' }).vm.$emit('update:modelValue', 'u-bob');
    await flushPromises();
    void vm;

    const submitBtn = wrapper.findAll('button').find((b) => b.text().includes('Request & Auto-Approve'));
    expect(submitBtn).toBeDefined();
    await submitBtn!.trigger('click');
    await flushPromises();

    expect(mockCreateRequest).toHaveBeenCalledWith(
      expect.objectContaining({ on_behalf_of_user_id: 'u-bob' }),
    );
  });
});

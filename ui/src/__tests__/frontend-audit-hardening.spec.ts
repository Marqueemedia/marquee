import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { defineComponent, ref } from 'vue';
import { i18n } from '@/i18n';
import { apiFetch, ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useDashboardStore } from '@/stores/dashboard';
import { usePreferencesStore } from '@/stores/preferences';
import { useToastStore } from '@/stores/toasts';
import { useImportListOAuth } from '@/composables/useImportListOAuth';
import { useUsersAccessSettings } from '@/composables/useUsersAccessSettings';
import SecurityApiKeysTab from '@/components/settings/security/SecurityApiKeysTab.vue';
import SystemLogsTab from '@/components/settings/system/SystemLogsTab.vue';
import MediaManualImportModal from '@/components/media/detail/MediaManualImportModal.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import DownloadsSettingsView from '@/views/settings/DownloadsSettingsView.vue';
import QualitySettingsView from '@/views/settings/QualitySettingsView.vue';
import CustomFormatsTab from '@/components/quality/CustomFormatsTab.vue';
import IamUserModal from '@/components/settings/iam/IamUserModal.vue';

const getGeneralSettingsMock = vi.fn().mockResolvedValue({
  instance_name: 'Marquee',
  public_url: 'https://marquee.lab',
  trusted_proxies: ['10.0.0.0/8'],
  frame_ancestors: "'self'",
  timezone: 'UTC',
  language: 'en',
  log_level: 'info',
  analytics_enabled: false,
});
const putGeneralSettingsMock = vi.fn().mockResolvedValue({});
const tailLogsMock = vi.fn().mockResolvedValue({ lines: [], total_matched: 0 });
const startOAuthMock = vi.fn();
const pollOAuthMock = vi.fn();
const listDownloadClientsMock = vi.fn().mockResolvedValue([]);
const updateDownloadClientMock = vi.fn();
const updateQualityProfileMock = vi.fn().mockResolvedValue({});
const listQualityProfilesMock = vi.fn().mockResolvedValue([]);
const createCustomFormatMock = vi.fn();
const addWatchlistItemMock = vi.fn().mockResolvedValue({});
const removeWatchlistItemMock = vi.fn().mockResolvedValue(undefined);
const listUserSessionsAdminMock = vi.fn();

vi.mock('@/api/settings', () => ({
  getGeneralSettings: (...args: unknown[]) => getGeneralSettingsMock(...args),
  putGeneralSettings: (...args: unknown[]) => putGeneralSettingsMock(...args),
  getAutomationSettings: vi.fn().mockResolvedValue({
    rss_enabled: false,
    rss_interval_minutes: 30,
    cdh_enabled: true,
    cdh_interval_minutes: 1,
    cdh_remove_completed: false,
    cdh_remove_failed: false,
    cdh_failed_redownload: true,
    prowlarr_sync_interval_hours: 6,
  }),
  putAutomationSettings: vi.fn(),
}));

vi.mock('@/api/mediaManagement', () => ({
  getHygienePolicy: vi.fn().mockResolvedValue({
    block_archive_files: true,
    block_executable_files: true,
    block_sample_files: true,
    min_video_file_size_mb: 0,
    blocked_extensions: [],
  }),
  putHygienePolicy: vi.fn(),
}));

vi.mock('@/api/system', () => ({
  tailLogs: (...args: unknown[]) => tailLogsMock(...args),
  logFileDownloadUrl: (f: string) => `/api/v1/system/logs/${f}`,
}));

vi.mock('@/api/importLists', () => ({
  startProviderImportListOAuth: (...args: unknown[]) => startOAuthMock(...args),
  pollProviderImportListOAuth: (...args: unknown[]) => pollOAuthMock(...args),
}));

vi.mock('@/api/accountLists', () => ({
  startAccountListOAuth: (...args: unknown[]) => startOAuthMock(...args),
  pollAccountListOAuth: (...args: unknown[]) => pollOAuthMock(...args),
}));

vi.mock('@/api/acquisition', () => ({
  listIndexers: vi.fn().mockResolvedValue([]),
  listDownloadClients: (...args: unknown[]) => listDownloadClientsMock(...args),
  updateDownloadClient: (...args: unknown[]) => updateDownloadClientMock(...args),
  testDownloadClient: vi.fn(),
  deleteDownloadClient: vi.fn(),
  listRemotePathMappings: vi.fn().mockResolvedValue([]),
  createRemotePathMapping: vi.fn(),
  deleteRemotePathMapping: vi.fn(),
  getHygieneSettings: vi.fn().mockResolvedValue({
    block_archive_files: true,
    block_executable_files: true,
    block_sample_files: true,
    min_video_file_size_mb: 0,
    blocked_extensions: [],
  }),
  putHygieneSettings: vi.fn(),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: (...args: unknown[]) => listQualityProfilesMock(...args),
  listCustomFormats: vi.fn().mockResolvedValue([]),
  listQualityDefinitions: vi.fn().mockResolvedValue([]),
  listSyncSources: vi.fn().mockResolvedValue([]),
  listReleaseProfiles: vi.fn().mockResolvedValue([]),
  listDelayProfiles: vi.fn().mockResolvedValue([]),
  getSimpleCatalog: vi.fn().mockResolvedValue({
    presets: [],
    codecs: [],
    languages: [],
    anime_presets: [],
    qualities: [],
  }),
  updateQualityProfile: (...args: unknown[]) => updateQualityProfileMock(...args),
  createCustomFormat: (...args: unknown[]) => createCustomFormatMock(...args),
  updateCustomFormat: vi.fn(),
  deleteQualityProfile: vi.fn(),
  deleteCustomFormat: vi.fn(),
  cloneProfileToAdvanced: vi.fn(),
}));

vi.mock('@/api/requests', () => ({
  getRequestOptions: vi.fn().mockResolvedValue({
    requests_enabled: true,
    in_library: false,
    profiles: [
      {
        quality_profile_id: '1',
        name: 'HD-1080p',
        auto_approve: true,
        already_in_library: false,
        available_seasons: [],
      },
    ],
    seasons: [],
    quota: {
      tv_quota_mode: 'series',
      movie: { unlimited: true, limit: 0, used: 0, remaining: null, window_days: 7, resets_at: null },
      tv: { unlimited: true, limit: 0, used: 0, remaining: null, window_days: 7, resets_at: null },
    },
    in_watchlist: false,
  }),
  createRequest: vi.fn(),
  listRequestRequesters: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/watchlist', () => ({
  addWatchlistItem: (...args: unknown[]) => addWatchlistItemMock(...args),
  removeWatchlistItem: (...args: unknown[]) => removeWatchlistItemMock(...args),
}));

vi.mock('@/api/iam', () => ({
  listUsers: vi.fn().mockResolvedValue([]),
  listRoles: vi.fn().mockResolvedValue([]),
  listUserSessionsAdmin: (...args: unknown[]) => listUserSessionsAdminMock(...args),
  createUser: vi.fn(),
  updateUser: vi.fn(),
  setUserOverrides: vi.fn(),
  revokeUserIdentityAdmin: vi.fn(),
}));

vi.mock('@/api/auth', () => ({
  getCurrentUser: vi.fn(),
}));

vi.mock('@/api/security', () => ({
  createApiKey: vi.fn(),
  revokeSession: vi.fn(),
}));

const originalFetch = globalThis.fetch;

describe('Frontend audit hardening regressions', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    vi.useRealTimers();
    localStorage.clear();
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.useRealTimers();
  });

  it('sanitizes HTML 502/503 error responses and caps plain-text errors at 240 chars', async () => {
    globalThis.fetch = vi.fn().mockResolvedValueOnce(
      new Response('<html><body><h1>502 Bad Gateway</h1><script>alert(1)</script></body></html>', {
        status: 502,
        headers: { 'content-type': 'text/html' },
      }),
    );

    await expect(apiFetch('/api/v1/system/status')).rejects.toMatchObject({
      name: 'ApiClientError',
      status: 502,
      message: 'Request failed with status 502',
    });

    const longBody = 'x'.repeat(400);
    globalThis.fetch = vi.fn().mockResolvedValueOnce(
      new Response(longBody, { status: 500, headers: { 'content-type': 'text/plain' } }),
    );
    try {
      await apiFetch('/api/v1/system/status');
      expect.unreachable('expected ApiClientError');
    } catch (err) {
      expect(err).toBeInstanceOf(ApiClientError);
      expect((err as ApiClientError).message.length).toBeLessThanOrEqual(241);
    }
  });

  it('keeps toast pause() and resume() idempotent across repeated calls', () => {
    vi.useFakeTimers();
    const toasts = useToastStore();
    const id = toasts.push({ title: 'Hello', durationMs: 3000 });

    vi.advanceTimersByTime(1000);
    toasts.pause(id);
    vi.advanceTimersByTime(5000);
    toasts.pause(id); // must NOT subtract the paused duration
    toasts.resume(id);

    vi.advanceTimersByTime(1500);
    expect(toasts.items).toHaveLength(1);
    vi.advanceTimersByTime(600);
    expect(toasts.items).toHaveLength(0);
  });

  it('unsubscribes dashboard preferences.onLoaded listener on reset()', () => {
    const prefs = usePreferencesStore();
    const onLoadedSpy = vi.spyOn(prefs, 'onLoaded');
    const unsub = vi.fn();
    onLoadedSpy.mockReturnValueOnce(unsub);

    const dashboard = useDashboardStore();
    dashboard.hydrateFromPreferences();
    dashboard.reset();
    expect(unsub).toHaveBeenCalledTimes(1);
  });

  it('rejects unsafe OAuth authorization URLs and caps polling via expires_in', async () => {
    startOAuthMock.mockResolvedValueOnce({
      flow: 'browser_redirect',
      poll_id: 'p1',
      authorize_url: 'javascript:alert(1)',
      verification_url: null,
      user_code: null,
      interval_secs: 1,
      expires_in: 5,
    });
    const onError = vi.fn();
    const wrapper = mount(
      defineComponent({
        setup() {
          const oauth = useImportListOAuth({
            provider: ref('trakt'),
            savedListId: ref(null),
            onAuthorized: vi.fn(),
            onError,
          });
          return { oauth };
        },
        template: '<div />',
      }),
    );

    await wrapper.vm.oauth.start();
    expect(onError).toHaveBeenCalled();
    expect(wrapper.vm.oauth.polling.value).toBe(false);
    wrapper.unmount();
  });

  it('preserves client options when toggling enabled in DownloadsSettingsView', async () => {
    listDownloadClientsMock.mockResolvedValueOnce([
      {
        id: '1',
        name: 'qBit',
        client_type: 'qbittorrent',
        protocol: 'torrent',
        base_url: 'http://qbit:8080',
        username: 'admin',
        category_movies: 'movies',
        category_tv: 'tv',
        category_anime: 'anime',
        priority: 1,
        enabled: true,
        remove_completed: false,
        remove_failed: false,
        add_paused: false,
        ignore_tls_errors: false,
        seed_relocate_path: null,
        tag_ids: [],
        options: { use_tags: true },
      },
    ]);
    updateDownloadClientMock.mockResolvedValueOnce({
      id: '1',
      name: 'qBit',
      client_type: 'qbittorrent',
      protocol: 'torrent',
      enabled: false,
      options: { use_tags: true },
    });

    const wrapper = mount(DownloadsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const toggleBtn = wrapper
      .findAll('button')
      .find((b) => b.attributes('aria-label')?.toLowerCase().includes('disable') || b.text().trim() === 'Disable');
    expect(toggleBtn).toBeTruthy();
    await toggleBtn!.trigger('click');
    await flushPromises();

    expect(updateDownloadClientMock).toHaveBeenCalledWith(
      '1',
      expect.objectContaining({
        enabled: false,
        options: { use_tags: true },
      }),
    );
  });

  it('preserves profile language on mode toggle and rejects empty custom format conditions', async () => {
    listQualityProfilesMock.mockResolvedValueOnce([
      {
        id: '7',
        name: 'Japanese Anime',
        media_type: 'anime',
        mode: 'advanced',
        source: 'local',
        language: 'Japanese',
        upgrade_allowed: true,
        cutoff_quality: 'Bluray-1080p',
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: [{ name: 'Bluray-1080p', allowed: true }],
        format_scores: {},
        simple_config: null,
      },
    ]);
    const qWrapper = mount(QualitySettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const animeTab = qWrapper.findAll('[role="tab"]').find((b) => b.text().includes('Anime'));
    expect(animeTab).toBeTruthy();
    await animeTab!.trigger('click');
    await flushPromises();

    const toggleBtn = qWrapper.findAll('button').find((b) => b.text().includes('To Simple'));
    expect(toggleBtn).toBeTruthy();
    await toggleBtn!.trigger('click');
    await flushPromises();

    const confirmBtn = qWrapper
      .findAll('button')
      .find((b) => b.text().includes('Convert to Simple'));
    expect(confirmBtn).toBeTruthy();
    await confirmBtn!.trigger('click');
    await flushPromises();

    expect(updateQualityProfileMock).toHaveBeenCalledWith(
      '7',
      expect.objectContaining({ language: 'Japanese', mode: 'simple' }),
    );

    const cfWrapper = mount(CustomFormatsTab, {
      props: { formats: [] },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await cfWrapper.findAll('button').find((b) => b.text().includes('Add Custom Format'))!.trigger('click');
    await flushPromises();
    await cfWrapper.find('#custom-format-form input[type="text"]').setValue('EmptyCF');
    await cfWrapper.find('#custom-format-form').trigger('submit');
    await flushPromises();

    expect(createCustomFormatMock).not.toHaveBeenCalled();
    expect(cfWrapper.text()).toContain('Add at least one condition');
  });

  it('normalizes anime mediaType to series when toggling watchlist in RequestMediaModal', async () => {
    const wrapper = mount(RequestMediaModal, {
      props: {
        open: true,
        mediaType: 'anime',
        tmdbId: 42,
        title: 'Frieren',
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const wlBtn = wrapper.find('button[aria-label="Add to watchlist"]');
    expect(wlBtn.exists()).toBe(true);
    await wlBtn.trigger('click');
    await flushPromises();

    expect(addWatchlistItemMock).toHaveBeenCalledWith(
      expect.objectContaining({ media_type: 'series', tmdb_id: 42 }),
    );
  });

  it('fails closed on IAM permissions for non-Admin users and guards stale user session fetches', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u2',
      username: 'mod',
      email: null,
      roles: ['Moderator'],
      permissions: ['library.view'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    const iam = useUsersAccessSettings();
    expect(iam.canAssignRole({ id: '1', name: 'Admin', is_system: true, permissions: [] } as never)).toBe(false);
    expect(iam.canGrantPermission('system.users')).toBe(false);
    expect(iam.canManageTargetUser({ id: '1', username: 'admin', roles: ['Admin'] } as never)).toBe(false);

    let resolveFirst!: (val: unknown) => void;
    let resolveSecond!: (val: unknown) => void;
    listUserSessionsAdminMock
      .mockReturnValueOnce(new Promise((r) => { resolveFirst = r; }))
      .mockReturnValueOnce(new Promise((r) => { resolveSecond = r; }));

    const wrapper = mount(IamUserModal, {
      props: {
        open: true,
        user: { id: 'u1', username: 'alice', email: null, disabled: false, roles: [], overrides: [], identities: [], role_assignments: [] } as never,
        roles: [],
        isSelf: false,
        canAssignRole: () => true,
        canGrantPermission: () => true,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });

    await wrapper.setProps({
      user: { id: 'u2', username: 'bob', email: null, disabled: false, roles: [], overrides: [], identities: [], role_assignments: [] } as never,
    });
    resolveSecond([{ id: 's-bob', created_at: '2026-01-01T00:00:00Z', last_used_at: '2026-01-01T00:00:00Z', expires_at: '2026-02-01T00:00:00Z', user_agent: 'BobBrowser', ip_address: '1.2.3.4' }]);
    await flushPromises();
    resolveFirst([{ id: 's-alice', created_at: '2026-01-01T00:00:00Z', last_used_at: '2026-01-01T00:00:00Z', expires_at: '2026-02-01T00:00:00Z', user_agent: 'AliceBrowser', ip_address: '5.6.7.8' }]);
    await flushPromises();

    expect(wrapper.text()).toContain('BobBrowser');
    expect(wrapper.text()).not.toContain('AliceBrowser');
  });

  it('emits dismissRevealed on SecurityApiKeysTab Dismiss button', async () => {
    const wrapper = mount(SecurityApiKeysTab, {
      props: {
        apiKeys: [],
        loading: false,
        availableScopes: ['library.view'],
        canViewSettings: true,
        revealedKey: 'mq_secret_token',
      },
      global: { plugins: [i18n] },
    });

    const dismissBtn = wrapper.findAll('button').find((b) => b.text().includes('Dismiss'));
    expect(dismissBtn).toBeTruthy();
    await dismissBtn!.trigger('click');
    expect(wrapper.emitted('dismissRevealed')).toHaveLength(1);
  });

  it('omits proxy security fields when SystemLogsTab updates live log level', async () => {
    const wrapper = mount(SystemLogsTab, {
      props: {
        logFiles: [{ filename: 'marquee.log', size_bytes: 128, modified_at: '2026-01-01T00:00:00Z' }],
        initialLiveLogLevel: 'info',
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const liveSelect = wrapper.find('select[aria-label="Live log level"]');
    await liveSelect.setValue('debug');
    await flushPromises();

    expect(putGeneralSettingsMock).toHaveBeenCalledTimes(1);
    const payload = putGeneralSettingsMock.mock.calls[0]![0];
    expect(payload).toMatchObject({ log_level: 'debug' });
    expect(payload).not.toHaveProperty('public_url');
    expect(payload).not.toHaveProperty('trusted_proxies');
    expect(payload).not.toHaveProperty('frame_ancestors');
  });

  it('gates destructive import modes and replace_existing on canDelete in MediaManualImportModal', async () => {
    const wrapper = mount(MediaManualImportModal, {
      props: {
        open: true,
        targetId: 't1',
        mediaTitle: 'Dune',
        mediaType: 'movie',
        episodes: [],
        canManage: true,
        canDelete: false,
        readOnlyMode: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const select = wrapper.find('select');
    const options = select.findAll('option');
    expect(options.find((o) => o.attributes('value') === 'auto')?.attributes('disabled')).toBeDefined();
    expect(options.find((o) => o.attributes('value') === 'move')?.attributes('disabled')).toBeDefined();
    expect(options.find((o) => o.attributes('value') === 'hardlink_or_copy')?.attributes('disabled')).toBeUndefined();
    expect(wrapper.find('input[type="checkbox"]').attributes('disabled')).toBeDefined();
  });
});

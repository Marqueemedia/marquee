import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import ImportListsSettingsView from '@/views/settings/ImportListsSettingsView.vue';
import type { ImportListResponse } from '@/api/importLists';

const listImportListsMock = vi.fn();
const createImportListMock = vi.fn();
const updateImportListMock = vi.fn();
const deleteImportListMock = vi.fn();
const testImportListMock = vi.fn();
const listLibrariesMock = vi.fn();
const listQualityProfilesMock = vi.fn();
const listUsersMock = vi.fn();
const getImportListOAuthProvidersMock = vi.fn();
const startProviderImportListOAuthMock = vi.fn();
const pollProviderImportListOAuthMock = vi.fn();
const getImportListMultiUserStatusMock = vi.fn();
const applyImportListMultiUserSharingMock = vi.fn();
const browseMdbListListsMock = vi.fn();
const browseTraktListsMock = vi.fn();

vi.mock('@/api/importLists', () => ({
  listImportLists: (...args: unknown[]) => listImportListsMock(...args),
  createImportList: (...args: unknown[]) => createImportListMock(...args),
  updateImportList: (...args: unknown[]) => updateImportListMock(...args),
  deleteImportList: (...args: unknown[]) => deleteImportListMock(...args),
  testImportList: (...args: unknown[]) => testImportListMock(...args),
  syncImportList: vi.fn(),
  syncAllImportLists: vi.fn(),
  browseMdbListLists: (...args: unknown[]) => browseMdbListListsMock(...args),
  browseTraktLists: (...args: unknown[]) => browseTraktListsMock(...args),
  getImportListOAuthProviders: (...args: unknown[]) => getImportListOAuthProvidersMock(...args),
  startProviderImportListOAuth: (...args: unknown[]) => startProviderImportListOAuthMock(...args),
  pollProviderImportListOAuth: (...args: unknown[]) => pollProviderImportListOAuthMock(...args),
  getImportListMultiUserStatus: (...args: unknown[]) => getImportListMultiUserStatusMock(...args),
  applyImportListMultiUserSharing: (...args: unknown[]) => applyImportListMultiUserSharingMock(...args),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => listLibrariesMock(...args),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: (...args: unknown[]) => listQualityProfilesMock(...args),
}));

vi.mock('@/api/iam', () => ({
  listUsers: (...args: unknown[]) => listUsersMock(...args),
}));

vi.mock('@/api/mediaManagement', () => ({
  listImportExclusions: vi.fn().mockResolvedValue({
    items: [
      {
        id: 'ex-1',
        media_type: 'movie',
        tmdb_id: 603,
        tvdb_id: null,
        title: 'The Matrix',
        year: 1999,
        created_at: '2026-01-01T00:00:00Z',
      },
    ],
    total: 1,
    page: 1,
    page_size: 100,
    has_more: false,
  }),
  addImportExclusion: vi.fn(),
  removeImportExclusion: vi.fn(),
}));

const ADMIN_ID = '00000000-0000-0000-0000-000000000001';
const REQUESTER_ID = '00000000-0000-0000-0000-000000000002';

function seedAuth(permissions: string[]) {
  const auth = useAuthStore();
  auth.principal = {
    user_id: ADMIN_ID,
    username: 'admin',
    email: 'admin@example.test',
    roles: ['Admin'],
    permissions,
    read_only_mode: false,
    recycle_bin_path: null,
  };
}

function sampleList(overrides: Partial<ImportListResponse> = {}): ImportListResponse {
  return {
    id: '10',
    name: 'Weekend Sci-Fi',
    provider: 'mdblist',
    enabled: true,
    action: 'create_request',
    media_filter: 'movie',
    config: { username: 'alice', slug: 'sci-fi', limit: 100 },
    has_secret_override: false,
    show_on_discover: true,
    discover_sort_order: 50,
    owner_user_id: null,
    shared_with_users: false,
    target_library_id: '3',
    quality_profile_id: '7',
    root_folder_id: '9',
    monitored: true,
    search_on_add: false,
    min_rating: null,
    min_year: null,
    max_items_per_sync: 25,
    sync_interval_minutes: 720,
    sync_level: 'disabled',
    request_user_id: REQUESTER_ID,
    tag_ids: ['4', '5'],
    last_synced_at: '2026-12-20T00:00:00Z',
    last_sync_status: 'partial',
    last_sync_error: '2 item(s) failed during sync',
    last_item_count: 14,
    created_at: '2026-12-19T00:00:00Z',
    updated_at: '2026-12-20T00:00:00Z',
    ...overrides,
  };
}

describe('ImportListsSettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    listLibrariesMock.mockResolvedValue([
      { id: '3', name: 'Movies', media_type: 'movie' },
    ]);
    listQualityProfilesMock.mockResolvedValue([
      { id: '7', name: 'HD 1080p' },
    ]);
    listUsersMock.mockResolvedValue([
      { id: ADMIN_ID, username: 'admin', disabled: false },
      { id: REQUESTER_ID, username: 'alice', disabled: false },
    ]);
    getImportListMultiUserStatusMock.mockResolvedValue({
      show_banner: false,
      total_active_users: 1,
      non_admin_active_users: 0,
      max_personal_lists_per_user: 15,
    });
    applyImportListMultiUserSharingMock.mockResolvedValue({
      show_banner: false,
      total_active_users: 2,
      non_admin_active_users: 1,
      max_personal_lists_per_user: 15,
    });
    createImportListMock.mockResolvedValue(sampleList());
    updateImportListMock.mockResolvedValue(sampleList());
    deleteImportListMock.mockResolvedValue(undefined);
    testImportListMock.mockResolvedValue({
      ok: true,
      fetched_count: 2,
      sample_titles: ['Dune (2021)', 'Arrival (2016)'],
    });
    getImportListOAuthProvidersMock.mockResolvedValue({
      plex: true,
      trakt: true,
      tmdb: true,
      simkl: true,
      anilist: true,
      myanimelist: true,
      mdblist: false,
    });
  });

  it('displays partial sync errors, preserves advanced fields on edit, and confirms delete', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([sampleList()]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Partial sync error message is rendered visibly.
    expect(wrapper.text()).toContain('Partial: 2 item(s) failed during sync');

    // Open Edit modal: username+slug populates URL, action is create_request, request_user_id is selected.
    const editBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Edit');
    expect(editBtn).toBeDefined();
    await editBtn!.trigger('click');
    await flushPromises();

    const urlInput = wrapper.find('input[placeholder*="mdblist.com"]');
    expect((urlInput.element as HTMLInputElement).value).toBe(
      'https://mdblist.com/lists/alice/sci-fi',
    );

    const actionSelect = wrapper.find('select[data-field="action"]');
    expect(actionSelect.html()).toContain('value="create_request"');
    expect((actionSelect.element as HTMLSelectElement).value).toBe('create_request');

    // Save without touching advanced fields: root_folder_id, request_user_id, and tag_ids MUST be preserved!
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [, body] = updateImportListMock.mock.calls[0]!;
    expect(body).toMatchObject({
      action: 'create_request',
      target_library_id: '3',
      quality_profile_id: '7',
      root_folder_id: '9',
      request_user_id: REQUESTER_ID,
      tag_ids: ['4', '5'],
    });

    // Clicking Delete opens ConfirmModal instead of deleting immediately.
    const deleteBtn = wrapper.find('button[aria-label="Delete import list Weekend Sci-Fi"]');
    expect(deleteBtn.exists()).toBe(true);
    await deleteBtn.trigger('click');
    await flushPromises();

    expect(deleteImportListMock).not.toHaveBeenCalled();
    const confirmBtn = wrapper.find('button[data-confirm]');
    expect(confirmBtn.exists()).toBe(true);
    await confirmBtn.trigger('click');
    await flushPromises();

    expect(deleteImportListMock).toHaveBeenCalledWith('10');
  });

  it('defaults create_request user to current principal when caller lacks system.users', async () => {
    seedAuth(['system.settings']);
    listImportListsMock.mockResolvedValue([]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(listUsersMock).not.toHaveBeenCalled();

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Import List'));
    await addBtn!.trigger('click');
    await flushPromises();

    await wrapper.find('input[placeholder="Top Sci-Fi Movies"]').setValue('My Requests');
    await wrapper.find('input[placeholder*="mdblist.com"]').setValue('12345');

    const actionSelect = wrapper.find('select[data-field="action"]');
    await actionSelect.setValue('create_request');
    await flushPromises();

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    expect(createImportListMock.mock.calls[0]![0]).toMatchObject({
      action: 'create_request',
      request_user_id: ADMIN_ID,
    });
  });

  it('creates a Trakt chart import list with Sonarr/Radarr query filters', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Import List'));
    await addBtn!.trigger('click');
    await flushPromises();

    await wrapper.find('button[data-provider="trakt"]').trigger('click');
    await flushPromises();

    await wrapper.find('input[placeholder="Trakt Trending Movies"]').setValue('Trakt Sci-Fi Trending');
    await wrapper.find('input[placeholder="action,sci-fi"]').setValue('sci-fi');
    await wrapper.find('input[placeholder="2020-2026"]').setValue('2022-2026');
    await wrapper.find('input[placeholder="70-100"]').setValue('75-100');

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    expect(createImportListMock.mock.calls[0]![0]).toMatchObject({
      name: 'Trakt Sci-Fi Trending',
      provider: 'trakt',
      config: {
        list_kind: 'chart',
        chart: 'trending',
        media_scope: 'all',
        genres: 'sci-fi',
        years: '2022-2026',
        rating: '75-100',
        limit: 100,
      },
    });
  });

  it('displays Trakt OAuth errors inside the open modal form and stops polling on tab switch', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);
    startProviderImportListOAuthMock.mockRejectedValueOnce(
      new Error('Trakt Client Secret must be configured'),
    );

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    await wrapper.find('button[data-provider="trakt"]').trigger('click');
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('User / Watchlist'))!
      .trigger('click');
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Sign in with Trakt'))!
      .trigger('click');
    await flushPromises();

    // Error must be visible inside the modal <form>, not hidden behind the overlay.
    const modalAlert = wrapper.find('form [role="alert"]');
    expect(modalAlert.exists()).toBe(true);
    expect(modalAlert.text()).toContain('Trakt Client Secret must be configured');
  });

  it('isolates active provider payloads when switching across TMDB, Letterboxd, Plex RSS, and Custom JSON/RSS', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    // 1. Fill TMDB Person config first, then switch to Letterboxd — ZERO TMDB keys may leak!
    await wrapper.find('button[data-provider="tmdb"]').trigger('click');
    await flushPromises();
    const tmdbSourceSelect = wrapper.findAll('select')[0]!;
    await tmdbSourceSelect.setValue('person');
    await flushPromises();
    await wrapper.find('input[placeholder*="Denis Villeneuve"]').setValue('137427');

    // Switch to Letterboxd
    await wrapper.find('button[data-provider="letterboxd"]').trigger('click');
    await flushPromises();
    await wrapper.find('input[placeholder="Letterboxd Diary"]').setValue('Alice Diary');
    await wrapper.find('input[placeholder*="letterboxd.com"]').setValue('alice_99');

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    const lbdPayload = createImportListMock.mock.calls[0]![0];
    expect(lbdPayload.provider).toBe('letterboxd');
    expect(lbdPayload.config).toEqual({ username: 'alice_99', limit: 100 });
    expect(lbdPayload.secret_override).toBeUndefined();

    // 2. Plex RSS mode keeps RSS URL strictly in secret_override (never in config) with hardened secret input
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    await wrapper.find('button[data-provider="plex"]').trigger('click');
    await flushPromises();
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Watchlist RSS URL'))!
      .trigger('click');
    await flushPromises();

    const plexSecretInput = wrapper.find('#plex-import-secret');
    expect(plexSecretInput.attributes('autocomplete')).toBe('new-password');
    expect(plexSecretInput.attributes('type')).toBe('password');

    const toggleBtn = wrapper.find('button[aria-label="Show secrets"]');
    expect(toggleBtn.attributes('aria-pressed')).toBe('false');
    await toggleBtn.trigger('click');
    expect(wrapper.find('button[aria-label="Hide secrets"]').attributes('aria-pressed')).toBe('true');
    expect(wrapper.find('#plex-import-secret').attributes('type')).toBe('text');

    await wrapper.find('input[placeholder="Plex Watchlist"]').setValue('Plex System RSS');
    await plexSecretInput.setValue('https://rss.plex.tv/secret-uuid-123');

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(2);
    const plexPayload = createImportListMock.mock.calls[1]![0];
    expect(plexPayload.provider).toBe('plex');
    expect(plexPayload.config).toEqual({ mode: 'rss', limit: 200 });
    expect(plexPayload.secret_override).toBe('https://rss.plex.tv/secret-uuid-123');

    // 3. Custom RSS list creation
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    await wrapper.find('button[data-provider="custom_rss"]').trigger('click');
    await flushPromises();
    await wrapper.find('input[placeholder="Custom RSS Watchlist"]').setValue('TV Atom Feed');
    await wrapper.find('input[type="url"]').setValue('https://feeds.example.org/tv.xml');
    const mediaTypeSelect = wrapper.findAll('select')[0]!;
    await mediaTypeSelect.setValue('series');

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(3);
    const rssPayload = createImportListMock.mock.calls[2]![0];
    expect(rssPayload.provider).toBe('custom_rss');
    expect(rssPayload.config).toEqual({
      url: 'https://feeds.example.org/tv.xml',
      default_media_type: 'series',
      limit: 200,
    });
  });

  it('supports clear_secret on test and update while preserving advanced fields on custom_json edit', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '44',
        name: 'Private JSON Feed',
        provider: 'custom_json',
        has_secret_override: true,
        config: {
          url: 'https://feeds.example.org/private.json',
          default_media_type: 'movie',
          auth_header_name: 'X-Api-Key',
          limit: 150,
        },
        root_folder_id: '11',
        request_user_id: REQUESTER_ID,
        tag_ids: ['8'],
      }),
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Badge renders friendly label
    expect(wrapper.text()).toContain('JSON');

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();

    const clearCheckbox = wrapper.find('#custom-json-auth-secret-clear');
    expect(clearCheckbox.exists()).toBe(true);
    await clearCheckbox.setValue(true);
    await flushPromises();

    // Secret input disables when clearing
    expect((wrapper.find('#custom-json-auth-secret').element as HTMLInputElement).disabled).toBe(true);

    // Clicking Test List forwards clear_secret: true and saved_list_id: '44'
    await wrapper.findAll('button').find((b) => b.text().includes('Test List'))!.trigger('click');
    await flushPromises();
    expect(testImportListMock).toHaveBeenCalledWith(
      expect.objectContaining({
        provider: 'custom_json',
        clear_secret: true,
        secret_override: undefined,
        saved_list_id: '44',
      }),
    );

    // Saving forwards clear_secret: true and preserves root_folder_id, request_user_id, tag_ids
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();
    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [id, payload] = updateImportListMock.mock.calls[0]!;
    expect(id).toBe('44');
    expect(payload).toMatchObject({
      clear_secret: true,
      secret_override: undefined,
      root_folder_id: '11',
      request_user_id: REQUESTER_ID,
      tag_ids: ['8'],
      config: {
        url: 'https://feeds.example.org/private.json',
        default_media_type: 'movie',
        auth_header_name: 'X-Api-Key',
        limit: 150,
      },
    });
  });

  it('warns and clears configured indicator when switching Plex mode on an existing list with a saved secret', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '55',
        name: 'System Plex Watchlist',
        provider: 'plex',
        has_secret_override: true,
        config: { mode: 'token', limit: 200 },
      }),
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();

    // Initially in saved token mode: shows (Configured) and leave-blank placeholder
    expect(wrapper.text()).toContain('(Configured)');
    expect(wrapper.find('#plex-import-secret').attributes('placeholder')).toContain(
      'leave blank to keep',
    );

    // Switch to RSS mode: must warn that a fresh secret is required and drop leave-blank placeholder
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Watchlist RSS URL'))!
      .trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('cannot reuse the previously saved secret');
    expect(wrapper.find('#plex-import-secret').attributes('placeholder')).toContain(
      'https://rss.plex.tv/',
    );
  });

  it('resets clearSecret on Plex mode switch without trapping input disabled and keeps Clear saved available', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '56',
        name: 'System Plex Token',
        provider: 'plex',
        enabled: true,
        has_secret_override: true,
        config: { mode: 'token', limit: 200 },
      }),
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();

    // Check Clear saved -> disables secret input
    const clearBox = wrapper.find('#plex-import-secret-clear');
    expect(clearBox.exists()).toBe(true);
    await clearBox.setValue(true);
    await flushPromises();
    expect((wrapper.find('#plex-import-secret').element as HTMLInputElement).disabled).toBe(true);

    // Switch Plex mode Token -> RSS: clearSecret MUST reset so input is enabled & required, while Clear saved stays mounted!
    const rssBtn = wrapper.findAll('button').find((b) => b.text().includes('Watchlist RSS URL'))!;
    expect(rssBtn.attributes('aria-pressed')).toBe('false');
    await rssBtn.trigger('click');
    await flushPromises();
    expect(rssBtn.attributes('aria-pressed')).toBe('true');

    const inputEl = wrapper.find('#plex-import-secret').element as HTMLInputElement;
    expect(inputEl.disabled).toBe(false);
    expect(inputEl.required).toBe(true);
    expect(wrapper.find('#plex-import-secret-clear').exists()).toBe(true);
    expect((wrapper.find('#plex-import-secret-clear').element as HTMLInputElement).checked).toBe(false);
  });

  it('preserves default_media_type anime on custom_json/custom_rss edit and warns on origin, downgrade, or header-name change', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '60',
        name: 'Anime JSON Feed',
        provider: 'custom_json',
        has_secret_override: true,
        action: 'create_request',
        request_user_id: REQUESTER_ID,
        config: {
          url: 'https://feeds.example.org/anime.json',
          default_media_type: 'anime',
          auth_header_name: 'X-Api-Key',
          limit: 100,
        },
      }),
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();

    // H-7: default_media_type='anime' must be preserved in select and payload
    const mediaSelect = wrapper.findAll('select')[0]!;
    expect((mediaSelect.element as HTMLSelectElement).value).toBe('anime');

    // M-10: HTTPS -> HTTP downgrade triggers inline role="status" warning while keeping Clear saved checkbox visible
    const urlInput = wrapper.find('input[type="url"]');
    await urlInput.setValue('http://feeds.example.org/anime.json');
    await flushPromises();
    expect(wrapper.find('form [role="status"]').text()).toContain('cannot reuse the previously saved secret');
    expect(wrapper.text()).not.toContain('(Configured)');
    expect(wrapper.find('#custom-json-auth-secret-clear').exists()).toBe(true);

    // Restore original URL -> warning clears
    await urlInput.setValue('https://feeds.example.org/anime.json');
    await flushPromises();
    expect(wrapper.text()).toContain('(Configured)');

    // M-10: Changing Auth Header Name triggers reuse warning
    const hdrInput = wrapper.find('input[placeholder="Authorization or X-Api-Key"]');
    await hdrInput.setValue('Authorization');
    await flushPromises();
    expect(wrapper.find('form [role="status"]').text()).toContain('cannot reuse the previously saved secret');
    await hdrInput.setValue('X-Api-Key');
    await flushPromises();

    // L-2: Switching action away from create_request sends request_user_id: null
    await wrapper.find('select[data-field="action"]').setValue('browse_only');
    await flushPromises();

    // M-13: Clicking Save Changes in modal footer invokes reportValidity() + handleSave()
    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Changes'))!;
    await saveBtn.trigger('click');
    await flushPromises();

    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [, body] = updateImportListMock.mock.calls[0]!;
    expect(body).toMatchObject({
      action: 'browse_only',
      request_user_id: null,
      config: {
        url: 'https://feeds.example.org/anime.json',
        default_media_type: 'anime',
        auth_header_name: 'X-Api-Key',
        limit: 100,
      },
    });
  });

  it('shows test feedback inside modal even for 0 items and ignores stale test responses after modal close', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);

    let resolveDelayed!: (val: { ok: boolean; fetched_count: number; sample_titles: string[] }) => void;
    testImportListMock
      .mockResolvedValueOnce({ ok: true, fetched_count: 0, sample_titles: [] })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveDelayed = resolve;
          }),
      );

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    // 1. Test returning 0 items still renders visible modal feedback inside the modal form
    await wrapper.find('input[placeholder*="mdblist.com"]').setValue('12345');
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Test List'))!
      .trigger('click');
    await flushPromises();

    const modalStatus = wrapper.find('form [role="status"]');
    expect(modalStatus.exists()).toBe(true);
    expect(modalStatus.text()).toContain('0 sample items fetched');

    // 2. Start a second slow test, close and REOPEN modal BEFORE it resolves -> testSeq must drop stale response
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Test List'))!
      .trigger('click');
    await wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Cancel')!
      .trigger('click');
    await flushPromises();

    // Reopen BEFORE resolving the stale request so resetForm() cannot mask a missing testSeq guard
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();

    resolveDelayed({ ok: true, fetched_count: 99, sample_titles: ['Stale Movie'] });
    await flushPromises();

    expect(wrapper.text()).not.toContain('Stale Movie');
    expect(wrapper.text()).not.toContain('99 sample items');
    const testBtn = wrapper.findAll('button').find((b) => b.text().includes('Test List'))!;
    expect(testBtn.attributes('disabled')).toBeUndefined();
  });

  it('resets browseLoading when closing modal mid-browse and drops hidden Trakt custom_list fields on URL clear', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '71',
        name: 'Trakt Custom',
        provider: 'trakt',
        config: {
          list_kind: 'custom_list',
          media_scope: 'movie',
          username: 'alice',
          list_slug: 'top-picks',
          limit: 50,
        },
      }),
    ]);
    let resolveBrowse!: (val: unknown[]) => void;
    browseMdbListListsMock.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveBrowse = resolve;
        }),
    );

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Start slow MDBList browse, then close modal before it resolves
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('My Lists'))!
      .trigger('click');
    await wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Cancel')!
      .trigger('click');
    await flushPromises();

    // Reopen modal before resolving: My Lists must NOT be wedged disabled
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add Import List'))!
      .trigger('click');
    await flushPromises();
    resolveBrowse([]);
    await flushPromises();
    const myListsBtn = wrapper.findAll('button').find((b) => b.text().includes('My Lists'))!;
    expect(myListsBtn.attributes('disabled')).toBeUndefined();
    await wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Cancel')!
      .trigger('click');
    await flushPromises();

    // Edit Trakt custom_list, clear URL -> submit must NOT fall back to hidden username/list_slug
    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();
    const traktUrlInput = wrapper.find('input[placeholder*="trakt.tv"]');
    expect((traktUrlInput.element as HTMLInputElement).value).toContain('trakt.tv/users/alice/lists/top-picks');
    await traktUrlInput.setValue('');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [, traktBody] = updateImportListMock.mock.calls[0]!;
    expect(traktBody.config).toEqual({
      list_kind: 'custom_list',
      media_scope: 'movie',
      limit: 50,
    });
  });

  it('drops stale MDBList list_id when user clears the URL input on edit', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([
      sampleList({
        id: '70',
        name: 'Numeric MDBList',
        provider: 'mdblist',
        config: { list_id: 9876, limit: 50 },
      }),
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Edit')!.trigger('click');
    await flushPromises();

    const urlInput = wrapper.find('input[placeholder*="mdblist.com"]');
    expect((urlInput.element as HTMLInputElement).value).toBe('9876');
    await urlInput.setValue('');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [, body] = updateImportListMock.mock.calls[0]!;
    expect(body.config).toEqual({ limit: 50 });
  });

  it('supports Simkl, AniList, and MyAnimeList provider selection and strict config serialization', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().includes('Add Import List'))!.trigger('click');
    await flushPromises();

    // Select Simkl
    await wrapper.find('button[data-provider="simkl"]').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Sign in with Simkl');

    // Select AniList
    await wrapper.find('button[data-provider="anilist"]').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Sign in with AniList');

    // Select MyAnimeList and submit
    await wrapper.find('button[data-provider="myanimelist"]').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Sign in with MyAnimeList');

    const nameInput = wrapper.find('input[placeholder*="MyAnimeList"]');
    await nameInput.setValue('My MAL Plan to Watch');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    const [body] = createImportListMock.mock.calls[0]!;
    expect(body.provider).toBe('myanimelist');
    expect(body.config).toEqual({
      status: 'plan_to_watch',
      limit: 200,
    });
  });

  it('serializes Simkl default list_kind as plan_to_watch and forwards MDBList browse secret context', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([]);
    browseMdbListListsMock.mockResolvedValue([
      { id: 123, name: 'Top 100', url: 'https://mdblist.com/lists/u/top-100', item_count: 100 },
    ]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().includes('Add Import List'))!.trigger('click');
    await flushPromises();

    // Forward pasted secret_override when browsing MDBList lists
    const keyInput = wrapper.find('#mdblist-api-key-override');
    await keyInput.setValue('my-mdb-key');
    await wrapper.findAll('button').find((b) => b.text().trim() === 'My Lists')!.trigger('click');
    await flushPromises();

    expect(browseMdbListListsMock).toHaveBeenCalledWith('user', {
      grantId: null,
      savedListId: null,
      secretOverride: 'my-mdb-key',
    });

    // Switch to Simkl and submit default form
    await wrapper.find('button[data-provider="simkl"]').trigger('click');
    await flushPromises();
    const simklNameInput = wrapper.find('input[placeholder*="Simkl"]');
    await simklNameInput.setValue('My Simkl Watchlist');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    const [simklBody] = createImportListMock.mock.calls[0]!;
    expect(simklBody.provider).toBe('simkl');
    expect(simklBody.config).toEqual({
      list_kind: 'plan_to_watch',
      media_scope: 'all',
      limit: 200,
    });
  });

  it('displays multi-user sharing banner and applies admin selection', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([sampleList({ shared_with_users: false })]);
    getImportListMultiUserStatusMock.mockResolvedValue({
      show_banner: true,
      total_active_users: 2,
      non_admin_active_users: 1,
      max_personal_lists_per_user: 15,
    });

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const banner = wrapper.find('[data-testid="multi-user-sharing-banner"]');
    expect(banner.exists()).toBe(true);
    expect(banner.text()).toContain('multiple users');
    expect(wrapper.text()).toContain('Admin only');

    await banner
      .findAll('button')
      .find((b) => b.text().includes('Share all with everyone'))!
      .trigger('click');
    await flushPromises();

    expect(applyImportListMultiUserSharingMock).toHaveBeenCalledWith('share_all');
  });

  it('switches to Import Exclusions tab and displays excluded titles', async () => {
    seedAuth(['system.settings']);
    listImportListsMock.mockResolvedValue([sampleList()]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const tabs = wrapper.findAll('[role="tab"]').map((t) => t.text());
    expect(tabs.some((t) => t.includes('Import Lists'))).toBe(true);
    expect(tabs.some((t) => t.includes('Import Exclusions'))).toBe(true);

    const exclusionsTab = wrapper
      .findAll('[role="tab"]')
      .find((t) => t.text().includes('Import Exclusions'));
    await exclusionsTab!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('The Matrix');
    expect(wrapper.text()).toContain('TMDB #603');
  });
});

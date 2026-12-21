import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import SetupView from '@/views/auth/SetupView.vue';
import { useAuthStore } from '@/stores/auth';

vi.mock('@/api/settings', () => ({
  getMetadataSettings: vi.fn().mockResolvedValue({
    use_marquee_relay: true,
    relay_available: true,
    tmdb_mode: 'relay',
    tvdb_mode: 'relay',
    has_tmdb_api_key: false,
    has_tvdb_api_key: false,
    has_tvdb_pin: false,
    tmdb_base_url: '',
    tvdb_base_url: '',
    language: 'en-US',
    region: 'US',
    prefer_english_titles: true,
    include_adult: false,
    default_episode_ordering: 'tvdb_aired',
    anime_mapping_sync_enabled: true,
    imdb_ratings_sync_enabled: false,
    tvmaze_enabled: true,
  }),
  putMetadataSettings: vi.fn().mockResolvedValue({
    use_marquee_relay: true,
    relay_available: true,
    tmdb_mode: 'api_key',
    tvdb_mode: 'relay',
    has_tmdb_api_key: true,
    has_tvdb_api_key: false,
    has_tvdb_pin: false,
    tmdb_base_url: '',
    tvdb_base_url: '',
    language: 'en-US',
    region: 'US',
    prefer_english_titles: true,
    include_adult: false,
    default_episode_ordering: 'tvdb_aired',
    anime_mapping_sync_enabled: true,
    imdb_ratings_sync_enabled: false,
    tvmaze_enabled: true,
  }),
  testTmdb: vi.fn().mockResolvedValue({ ok: true, token_type: 'relay', latency_ms: 42 }),
  testTvdb: vi.fn().mockResolvedValue({ ok: true, mode: 'relay', latency_ms: 35 }),
  testTvMaze: vi.fn(),
  syncAnimeMappings: vi.fn(),
  syncImdbRatings: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([]),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
  createLibrary: vi.fn(),
  updateLibrary: vi.fn(),
  scanAllLibraries: vi.fn().mockResolvedValue({ job_id: '1' }),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/acquisition', () => ({
  listDownloadClients: vi.fn().mockResolvedValue([]),
  listIndexers: vi.fn().mockResolvedValue([]),
  createDownloadClient: vi.fn(),
  updateDownloadClient: vi.fn(),
  createIndexer: vi.fn(),
  updateIndexer: vi.fn(),
  testDownloadClient: vi.fn(),
  testIndexer: vi.fn(),
}));

vi.mock('@/api/integrations', () => ({
  listMediaServers: vi.fn().mockResolvedValue([]),
  createMediaServer: vi.fn(),
  updateMediaServer: vi.fn(),
  testMediaServer: vi.fn(),
}));

describe('SetupView guided wizard', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  function makeRouter() {
    return createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/setup', component: SetupView },
        { path: '/', component: { template: '<div />' } },
      ],
    });
  }

  it('starts on Welcome mode picker when unauthenticated and advances to Admin form', async () => {
    const router = makeRouter();
    await router.push('/setup');
    await router.isReady();

    const wrapper = mount(SetupView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Welcome to Marquee v2');
    expect(wrapper.text()).toContain('Quick Setup');
    expect(wrapper.text()).toContain('Full Guided Setup');

    const createBtn = wrapper.findAll('button').find((b) => b.text().includes('Create Admin Account'));
    await createBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('STEP 0 · ADMINISTRATOR');
    expect(wrapper.text()).toContain('Confirm Password');

    const inputs = wrapper.findAll('input');
    await inputs[0].setValue('admin');
    await inputs[2].setValue('SecretPass123!');
    await inputs[3].setValue('DifferentPass123!');
    await flushPromises();

    // Live inline mismatch feedback before submitting
    expect(wrapper.text()).toContain('Passwords do not match.');

    // Eye toggle reveals password
    const showBtn = wrapper.find('button[aria-label="Show password"]');
    await showBtn.trigger('click');
    expect(inputs[2].attributes('type')).toBe('text');

    // Matching passwords show live match indicator
    await inputs[3].setValue('SecretPass123!');
    await flushPromises();
    expect(wrapper.text()).toContain('Passwords match');
  });

  it('opens post-auth guided wizard directly for authenticated Admin and steps through shared forms', async () => {
    const router = makeRouter();
    await router.push('/setup?wizard=1');
    await router.isReady();

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.settings', 'library.manage'],
      read_only_mode: false,
    };

    const wrapper = mount(SetupView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('Metadata Providers (TheTVDB & TMDB)');
    expect(wrapper.text()).toContain('Built-in Marquee Metadata Relay: Active');
    expect(wrapper.text()).toContain('Test TVDB');
    expect(wrapper.text()).toContain('Test TMDB');

    const skipBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Skip');
    await skipBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Media Libraries & Root Folders');
    expect(wrapper.text()).toContain('Add Movies');
  });
});

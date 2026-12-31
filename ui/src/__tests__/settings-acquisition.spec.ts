/**
 * Settings view specs covering Indexers, Delay Profiles, Download Clients, and Download Hygiene.
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';

vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>();
  return {
    ...actual,
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useRoute: () => ({ path: '/settings', query: {}, params: {} }),
  };
});
import IndexersSettingsView from '@/views/settings/IndexersSettingsView.vue';
import DownloadsSettingsView from '@/views/settings/DownloadsSettingsView.vue';
import QualitySettingsView from '@/views/settings/QualitySettingsView.vue';

vi.mock('@/api/settings', () => ({
  getGeneralSettings: vi.fn().mockResolvedValue({
    instance_name: 'Marquee Lab',
    public_url: 'https://marquee.example.com',
    trusted_proxies: [],
    frame_ancestors: "'self'",
    timezone: 'America/New_York',
    language: 'en',
    log_level: 'info',
    analytics_enabled: false,
  }),
  putGeneralSettings: vi.fn().mockImplementation((b) => Promise.resolve(b)),
  getProxyDiagnostics: vi.fn().mockResolvedValue({
    observed_peer_ip: '127.0.0.1',
    effective_client_ip: '127.0.0.1',
    effective_origin: 'https://marquee.example.com',
    is_https: true,
    matched_trusted_proxy: true,
    active_public_url: 'https://marquee.example.com',
    active_trusted_proxies: [],
    active_base_path: '',
    mounted_base_path: '',
    active_frame_ancestors: "'self'",
    observed_headers: { host: 'marquee.example.com', x_forwarded_for: null, x_forwarded_proto: null, x_forwarded_host: null, cf_connecting_ip: null },
    detected_forward_auth_headers: {},
    oidc_callback_url: 'https://marquee.example.com/auth/oidc/callback',
    plex_callback_url: 'https://marquee.example.com/login',
    suggestions: [],
  }),
  getAutomationSettings: vi.fn().mockResolvedValue({
    rss_sync_interval_minutes: 15,
    missing_upgrade_sweep_interval_minutes: 60,
    cdh_interval_seconds: 30,
    max_concurrent_downloads: 5,
    auto_search_on_add: true,
    auto_blocklist_on_failure: true,
    bad_groups_enabled: true,
    seadex_enabled: true,
    seadex_best_bonus: 3000,
    seadex_preferred_bonus: 1500,
    protocol_preference: 'none',
    broadcast_pre_air_guard_enabled: true,
    sequel_warmup_enabled: false,
    sweep_batch_size: 25,
    sweep_cooldown_hours: 24,
    max_auto_grabs_per_hour: 10,
  }),
  putAutomationSettings: vi.fn().mockImplementation((b) => Promise.resolve(b)),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'Movies 4K',
      media_type: 'movie',
      enabled: true,
      root_folders: [{ id: '10', library_id: '1', path: '/media/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
      default_tags: [],
      default_monitor_preset: 'all',
      default_minimum_availability: 'released',
      default_use_season_folders: true,
      monitor_on_scan: true,
      scan_quality_profile_mode: 'library_default',
      scan_label_mode: 'auto',
      scan_custom_label: null,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
  createLibrary: vi.fn(),
  updateLibrary: vi.fn(),
  deleteLibrary: vi.fn(),
  addRootFolder: vi.fn(),
  removeRootFolder: vi.fn(),
  scanLibrary: vi.fn().mockResolvedValue({ job_id: '1' }),
  createVirtualLibrary: vi.fn(),
  updateVirtualLibrary: vi.fn(),
  deleteVirtualLibrary: vi.fn(),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([{ id: '1', name: 'uhd', libraries: 1, total_usages: 3, created_at: '2026-01-01T00:00:00Z' }]),
  createTag: vi.fn(),
  deleteTag: vi.fn(),
}));

vi.mock('@/api/mediaManagement', () => ({
  getHygienePolicy: vi.fn().mockResolvedValue({
    block_no_video_torrents: true,
    blocked_extensions: ['.exe', '.iso'],
    blocked_filename_patterns: ['*codec*setup*'],
    allowed_patterns: [],
    block_packed_archives: false,
    packed_archive_wait_mins: 45,
  }),
  putHygienePolicy: vi.fn().mockImplementation((b) => Promise.resolve(b)),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([]),
  listCustomFormats: vi.fn().mockResolvedValue([]),
  listQualityDefinitions: vi.fn().mockResolvedValue([]),
  listSyncSources: vi.fn().mockResolvedValue([]),
  getSimpleCatalog: vi.fn().mockResolvedValue({
    movie_stages: [],
    series_stages: [],
    anime_stages: [],
    movie_presets: [],
    series_presets: [],
    anime_presets: [],
    quick_fill_templates: [],
  }),
  listReleaseProfiles: vi.fn().mockResolvedValue([]),
  createReleaseProfile: vi.fn(),
  updateReleaseProfile: vi.fn(),
  deleteReleaseProfile: vi.fn(),
  listDelayProfiles: vi.fn().mockResolvedValue([]),
  createDelayProfile: vi.fn(),
  updateDelayProfile: vi.fn(),
  deleteDelayProfile: vi.fn(),
}));

vi.mock('@/api/acquisition', () => ({
  listIndexers: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'Prowlarr Torrent',
      protocol: 'torznab',
      base_url: 'http://prowlarr:9696/1/',
      api_path: '/api',
      enabled: true,
      enable_rss: true,
      enable_automatic_search: true,
      enable_interactive_search: true,
      priority: 25,
      minimum_seeders: 1,
      freeleech_mode: 'none',
      allow_insecure_tls: false,
      has_api_key: true,
      categories: [],
      avg_response_ms: 120,
      consecutive_failures: 0,
      rate_limit_per_min: 60,
      source: 'prowlarr',
      created_at: '2026-01-01T00:00:00Z',
    },
    {
      id: '2',
      name: 'NZBgeek Manual',
      protocol: 'newznab',
      base_url: 'https://api.nzbgeek.info',
      api_path: '/api',
      enabled: false,
      enable_rss: true,
      enable_automatic_search: true,
      enable_interactive_search: true,
      priority: 30,
      minimum_seeders: 0,
      freeleech_mode: 'none',
      allow_insecure_tls: false,
      has_api_key: true,
      categories: [],
      avg_response_ms: 0,
      consecutive_failures: 0,
      rate_limit_per_min: 60,
      source: 'manual',
      created_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listDownloadClients: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'qBittorrent Main',
      client_type: 'qbittorrent',
      protocol: 'torrent',
      base_url: 'http://qbittorrent:8080',
      enabled: true,
      has_secret: true,
      priority: 1,
      category_movies: 'movies',
      category_tv: 'tv',
      category_anime: 'anime',
      add_paused: false,
      remove_completed: true,
      remove_failed: true,
      ignore_tls_errors: false,
      source: 'manual',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
    {
      id: '2',
      name: 'SABnzbd Backup',
      client_type: 'sabnzbd',
      protocol: 'usenet',
      base_url: 'http://sabnzbd:8080',
      enabled: false,
      has_secret: true,
      priority: 2,
      category_movies: 'movies',
      category_tv: 'tv',
      category_anime: 'anime',
      add_paused: false,
      remove_completed: true,
      remove_failed: true,
      ignore_tls_errors: false,
      source: 'manual',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listRemotePathMappings: vi.fn().mockResolvedValue([]),
  createIndexer: vi.fn(),
  updateIndexer: vi.fn(),
  deleteIndexer: vi.fn(),
  testIndexer: vi.fn(),
  testIndexerConfig: vi.fn(),
  resetIndexerHealth: vi.fn(),
  getProwlarrConfig: vi.fn().mockResolvedValue({
    base_url: 'http://prowlarr:9696',
    has_api_key: false,
    sync_indexers: true,
    tag_filter: '',
    last_synced_at: null,
  }),
  saveProwlarrConfig: vi.fn(),
  testProwlarr: vi.fn(),
  syncProwlarr: vi.fn(),
  runRssSync: vi.fn(),
  runSearchSweep: vi.fn(),
  createDownloadClient: vi.fn(),
  updateDownloadClient: vi.fn(),
  deleteDownloadClient: vi.fn(),
  testDownloadClient: vi.fn(),
  testDownloadClientConfig: vi.fn(),
  createRemotePathMapping: vi.fn(),
  deleteRemotePathMapping: vi.fn(),
}));

describe('Settings — Indexers & Downloads', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('renders IndexersSettingsView indexers list and Search & RSS tab without Release/Delay tabs', async () => {
    const wrapper = mount(IndexersSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.text()).toContain('Prowlarr Torrent');
    expect(wrapper.text()).toContain('Prowlarr Sync');
    expect(wrapper.text()).toContain('Manual');
    expect(wrapper.text()).toContain('Enabled');
    expect(wrapper.text()).toContain('Disabled');
    expect(wrapper.text()).toContain('torznab');
    expect(wrapper.text()).toContain('newznab');
    expect(wrapper.html()).toContain('text-info');
    expect(wrapper.html()).toContain('text-warn');
    expect(wrapper.text()).toContain('Search & RSS');
    expect(wrapper.text()).not.toContain('Release Profiles');
    expect(wrapper.text()).not.toContain('Delay Profiles');

    const autoTab = wrapper.findAll('button').find((b) => b.text().includes('Search & RSS'));
    await autoTab!.trigger('click');
    expect(wrapper.text()).toContain('RSS SYNC, SWEEP CADENCE');
    expect(wrapper.text()).not.toContain('Protocol Preference');

    const prowlarrTab = wrapper.findAll('button').find((b) => b.text().includes('Prowlarr Sync'));
    await prowlarrTab!.trigger('click');
    expect(wrapper.text()).not.toContain('Download Clients');
    expect(wrapper.text()).not.toContain('download clients');
  });

  it('renders Release & Delay tab in QualitySettingsView with Global Hybrid Protocol Preference, profile boxes, and full-parity modal', async () => {
    const qualityApi = await import('@/api/quality');
    const settingsApi = await import('@/api/settings');
    vi.mocked(qualityApi.listDelayProfiles).mockResolvedValue([
      {
        id: '1',
        name: 'Default',
        priority: 100,
        enabled: true,
        is_default: true,
        media_type: 'any',
        enable_usenet: true,
        enable_torrent: true,
        preferred_protocol: 'usenet',
        usenet_delay_mins: 180,
        torrent_delay_mins: 180,
        fallback_protocol_delay_mins: 60,
        min_usenet_age_mins: 15,
        bypass_if_highest_quality: true,
        bypass_if_above_cf_score: null,
        tag_ids: [],
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
      {
        id: '2',
        name: '4K Priority',
        priority: 10,
        enabled: true,
        is_default: false,
        media_type: 'any',
        enable_usenet: true,
        enable_torrent: true,
        preferred_protocol: 'torrent',
        usenet_delay_mins: 60,
        torrent_delay_mins: 60,
        fallback_protocol_delay_mins: 30,
        min_usenet_age_mins: 0,
        bypass_if_highest_quality: true,
        bypass_if_above_cf_score: 1500,
        tag_ids: ['1'],
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ]);
    vi.mocked(qualityApi.createDelayProfile).mockResolvedValue({
      id: '3',
      name: 'Anime Fast',
      priority: 10,
      enabled: true,
      is_default: false,
      media_type: 'any',
      enable_usenet: true,
      enable_torrent: true,
      preferred_protocol: 'torrent',
      usenet_delay_mins: 60,
      torrent_delay_mins: 60,
      fallback_protocol_delay_mins: 45,
      min_usenet_age_mins: 15,
      bypass_if_highest_quality: true,
      bypass_if_above_cf_score: 2000,
      tag_ids: ['1'],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });

    const wrapper = mount(QualitySettingsView, {
      attachTo: document.body,
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const advancedTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Advanced Rules'));
    expect(advancedTab).toBeDefined();
    await advancedTab!.trigger('click');
    await flushPromises();

    const delayTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Release & Delay'));
    expect(delayTab).toBeDefined();
    await delayTab!.trigger('click');
    await flushPromises();

    // Global Hybrid Protocol Preference card is present
    expect(wrapper.text()).toContain('GLOBAL HYBRID PROTOCOL PREFERENCE');
    expect(wrapper.text()).toContain('Default');
    expect(wrapper.text()).toContain('4K Priority');
    expect(wrapper.text()).toContain('#uhd');
    expect(wrapper.text()).toContain('CF ≥ 1500 bypass');

    // Select Usenet First override and save
    const protoSelect = wrapper.find('select[aria-label="Global Hybrid Protocol Preference"]');
    await protoSelect.setValue('prefer_usenet');
    expect(wrapper.text()).toContain('overrides per-profile protocol priority');
    const savePrefBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Preference'));
    await savePrefBtn!.trigger('click');
    await flushPromises();
    expect(settingsApi.putAutomationSettings).toHaveBeenCalledWith(
      expect.objectContaining({ protocol_preference: 'prefer_usenet' }),
    );

    // Open Add Delay Profile modal
    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Delay Profile'));
    await addBtn!.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain('Create Delay Profile');
    expect(dialog?.textContent).toContain('Behavior:');
    expect(dialog?.textContent).toContain('Prefer Paid NZB (Usenet)');
    expect(dialog?.textContent).toContain('Minimum Usenet Propagation Age: 15 min');

    // Fill name, pick Prefer Torrents, Short (1h) preset, tag #uhd, CF bypass 2000
    const nameInput = dialog!.querySelector('input[type="text"]') as HTMLInputElement;
    nameInput.value = 'Anime Fast';
    nameInput.dispatchEvent(new Event('input'));

    const modalButtons = Array.from(dialog!.querySelectorAll('button'));
    modalButtons.find((b) => b.textContent?.includes('Prefer Torrents'))!.click();
    modalButtons.find((b) => b.textContent?.includes('Short (1h)'))!.click();
    modalButtons.find((b) => b.textContent?.includes('#uhd'))!.click();
    await flushPromises();

    const numberInputs = Array.from(dialog!.querySelectorAll('input[type="number"]')) as HTMLInputElement[];
    // [0] = Priority, [1] = Fallback Protocol Wait Window, [2] = Optional CF Score Bypass Threshold
    numberInputs[1].value = '45';
    numberInputs[1].dispatchEvent(new Event('input'));
    numberInputs[2].value = '2000';
    numberInputs[2].dispatchEvent(new Event('input'));
    await flushPromises();

    expect(dialog?.textContent).toContain('Prefer Torrents; hold Usenet for 45m');
    expect(dialog?.textContent).toContain('Wait up to 60m for a better quality release');

    modalButtons.find((b) => b.textContent?.includes('Save Delay Profile'))!.click();
    await flushPromises();

    expect(qualityApi.createDelayProfile).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'Anime Fast',
        priority: 10,
        enabled: true,
        is_default: false,
        media_type: 'any',
        enable_usenet: true,
        enable_torrent: true,
        preferred_protocol: 'torrent',
        usenet_delay_mins: 60,
        torrent_delay_mins: 60,
        fallback_protocol_delay_mins: 45,
        min_usenet_age_mins: 15,
        bypass_if_highest_quality: true,
        bypass_if_above_cf_score: 2000,
        tag_ids: ['1'],
      }),
    );
    wrapper.unmount();
  });

  it('renders DownloadsSettingsView download clients list, quick toggle, modal enabled toggle, and handling tab', async () => {
    const acqApi = await import('@/api/acquisition');
    vi.mocked(acqApi.updateDownloadClient).mockResolvedValueOnce({
      id: '1',
      name: 'qBittorrent Main',
      client_type: 'qbittorrent',
      protocol: 'torrent',
      base_url: 'http://qbittorrent:8080',
      username: 'admin',
      has_secret: true,
      category_movies: 'movies',
      category_tv: 'tv',
      category_anime: 'anime',
      priority: 1,
      enabled: false,
      remove_completed: true,
      remove_failed: true,
      add_paused: false,
      ignore_tls_errors: false,
      seed_relocate_path: null,
      options: {
        post_import_category: null,
        qbit_content_layout: null,
        qbit_sequential_download: false,
        qbit_first_last_piece_prio: false,
        qbit_force_start: false,
        qbit_tags: [],
        usenet_recent_priority: 'default',
        usenet_older_priority: 'default',
        usenet_recent_age_days: null,
      },
      tag_ids: [],
      source: 'manual',
      last_error: null,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });

    const wrapper = mount(DownloadsSettingsView, {
      attachTo: document.body,
      global: { plugins: [i18n] },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('qBittorrent Main');
    expect(wrapper.text()).toContain('qBittorrent');
    expect(wrapper.text()).toContain('SABnzbd');
    expect(wrapper.text()).not.toContain('Prowlarr Sync');
    expect(wrapper.text()).toContain('Enabled');
    expect(wrapper.text()).toContain('Disabled');
    expect(wrapper.html()).toContain('text-info');
    expect(wrapper.html()).toContain('text-warn');
    expect(wrapper.text()).toContain('Download Handling');

    // Quick inline Disable toggle on client card
    const toggleBtn = wrapper.find('button[aria-label="Disable download client qBittorrent Main"]');
    expect(toggleBtn.exists()).toBe(true);
    await toggleBtn.trigger('click');
    await flushPromises();
    expect(acqApi.updateDownloadClient).toHaveBeenCalledWith(
      '1',
      expect.objectContaining({ enabled: false, secret: null }),
    );

    // Edit modal exposes the Enabled toggle directly (not hidden in collapsed Advanced)
    const editBtn = wrapper.find('button[aria-label="Edit download client qBittorrent Main"]');
    await editBtn.trigger('click');
    await flushPromises();
    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog!.querySelector('input[type="checkbox"][aria-label="Enabled"]')).not.toBeNull();
    wrapper.unmount();
  });

  it('supports one-click indexer Enable/Disable toggle and missing-client badge on IndexersSettingsView', async () => {
    const acqApi = await import('@/api/acquisition');
    vi.mocked(acqApi.updateIndexer).mockResolvedValueOnce({
      id: '1',
      name: 'Prowlarr Torrent',
      protocol: 'torznab',
      base_url: 'http://prowlarr:9696/1/',
      api_path: '/api',
      enabled: false,
      enable_rss: true,
      enable_automatic_search: true,
      enable_interactive_search: true,
      priority: 25,
      minimum_seeders: 1,
      freeleech_mode: 'none',
      allow_insecure_tls: false,
      has_api_key: true,
      categories: [],
      avg_response_ms: 120,
      consecutive_failures: 0,
      rate_limit_per_min: 60,
      source: 'prowlarr',
      tag_ids: [],
      skip_stalled_strikes: false,
      total_failures: 0,
      total_queries: 10,
      use_proxy: false,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });

    const wrapper = mount(IndexersSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    // NZBgeek Manual is disabled so no missing-client badge; Prowlarr Torrent is enabled and qBit is enabled
    expect(wrapper.text()).toContain('RSS · Auto · Interactive');
    const toggleBtn = wrapper.find('button[aria-label="Disable indexer Prowlarr Torrent"]');
    expect(toggleBtn.exists()).toBe(true);
    await toggleBtn.trigger('click');
    await flushPromises();
    expect(acqApi.updateIndexer).toHaveBeenCalledWith(
      '1',
      expect.objectContaining({ enabled: false, api_key: null }),
    );
  });

  it('renders Cross-Seed in Download Handling and Download Hygiene Policy in dedicated File Hygiene tab', async () => {
    const mmApi = await import('@/api/mediaManagement');
    const wrapper = mount(DownloadsSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    const handlingTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Download Handling'));
    expect(handlingTab).toBeDefined();
    await handlingTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('CROSS-SEED WEBHOOK INTEGRATION');
    expect(wrapper.text()).toContain('Min Speed Floor');
    expect(wrapper.text()).toContain('Max ETA Ceiling');
    expect(wrapper.text()).toContain('H&R Progress Guard');
    expect(wrapper.text()).not.toContain('DOWNLOAD HYGIENE POLICY');

    const hygieneTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('File Hygiene'));
    expect(hygieneTab).toBeDefined();
    await hygieneTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('DOWNLOAD HYGIENE POLICY');
    expect(wrapper.text()).toContain('Blocked Filename Patterns');
    expect(wrapper.text()).toContain('Allowed Exceptions');
    expect(wrapper.text()).toContain('Packed Archive Unpack Wait');
    const saveHygieneBtn = wrapper
      .findAll('button[type="submit"]')
      .find((b) => b.text().includes('Save Hygiene Policy'));
    expect(saveHygieneBtn).toBeDefined();
    await saveHygieneBtn!.element.closest('form')!.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(mmApi.putHygienePolicy).toHaveBeenCalledWith(
      expect.objectContaining({
        block_no_video_torrents: true,
        blocked_extensions: ['.exe', '.iso'],
        blocked_filename_patterns: ['*codec*setup*'],
        allowed_patterns: [],
        block_packed_archives: false,
        packed_archive_wait_mins: 45,
      }),
    );
  });

  it('hides Seed Relocate Path on rTorrent, removes local Browse on remote clients, and routes StorageTopologyCheck to downloads', async () => {
    const { default: DownloadClientFormModal } = await import(
      '@/components/settings/DownloadClientFormModal.vue'
    );
    const { healthSourceToSettingsRoute } =
      await vi.importActual<typeof import('@/api/system')>('@/api/system');
    expect(healthSourceToSettingsRoute('StorageTopologyCheck')).toBe('/settings/downloads');

    const wrapper = mount(DownloadClientFormModal, {
      props: { open: true, editing: null, initialType: 'qbittorrent', tags: [] },
      attachTo: document.body,
      global: { plugins: [i18n] },
    });
    await flushPromises();

    // Expand Advanced Behavior & Seeding
    const dialog = document.body.querySelector('[role="dialog"]')!;
    const advBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Advanced Behavior'),
    );
    expect(advBtn).toBeDefined();
    advBtn!.click();
    await flushPromises();

    // qBittorrent shows remote Seed Relocate Path without local Browse button
    expect(dialog.textContent).toContain('Seed Relocate Path — Remote Client Path');
    expect(dialog.textContent).toContain('Auto-TMM');
    const browseButtonsQbit = Array.from(dialog.querySelectorAll('button')).filter(
      (b) => b.textContent?.trim() === 'Browse',
    );
    expect(browseButtonsQbit.length).toBe(0);

    // Switching to rTorrent hides Seed Relocate Path completely
    const rtorrentBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('rTorrent'),
    );
    expect(rtorrentBtn).toBeDefined();
    rtorrentBtn!.click();
    await flushPromises();
    expect(dialog.textContent).not.toContain('Seed Relocate Path');

    // Switching to Torrent Blackhole shows local Completed Downloads Folder with Browse
    const blackholeBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Torrent Blackhole'),
    );
    expect(blackholeBtn).toBeDefined();
    blackholeBtn!.click();
    await flushPromises();
    expect(dialog.textContent).toContain('Completed Downloads Folder');
    wrapper.unmount();
  });

  it('ReleaseProfilesTab preserves media_type, indexer_id, and tag_ids across edit and toggle', async () => {
    const qualityApi = await import('@/api/quality');
    vi.mocked(qualityApi.updateReleaseProfile).mockReset();
    vi.mocked(qualityApi.updateReleaseProfile).mockResolvedValue({
      id: '7',
      name: 'Anime Subs',
      enabled: true,
      media_type: 'anime',
      required: ['SubsPlease'],
      ignored: ['CAM'],
      indexer_id: '2',
      tag_ids: ['1'],
      compile_warnings: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    } as never);

    const { default: ReleaseProfilesTab } = await import(
      '@/components/settings/indexers/ReleaseProfilesTab.vue'
    );
    const rp = {
      id: '7',
      name: 'Anime Subs',
      enabled: true,
      media_type: 'anime',
      required: ['SubsPlease'],
      ignored: ['CAM'],
      indexer_id: '2',
      tag_ids: ['1'],
      compile_warnings: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };
    const wrapper = mount(ReleaseProfilesTab, {
      props: {
        releaseProfiles: [rp as never],
        indexers: [{ id: '2', name: 'Nyaa' } as never],
        tags: [{ id: '1', name: 'uhd' } as never],
        tagNameMap: { '1': 'uhd' },
      },
      attachTo: document.body,
      global: { plugins: [i18n] },
    });

    // Toggle enabled -> must preserve media_type, indexer_id, and tag_ids.
    const toggleBtn = wrapper.find('button[aria-label="Disable release profile"]');
    await toggleBtn.trigger('click');
    await flushPromises();
    expect(qualityApi.updateReleaseProfile).toHaveBeenCalledWith('7', {
      name: 'Anime Subs',
      enabled: false,
      media_type: 'anime',
      required: ['SubsPlease'],
      ignored: ['CAM'],
      indexer_id: '2',
      tag_ids: ['1'],
    });

    vi.mocked(qualityApi.updateReleaseProfile).mockClear();
    // Edit and save without touching scope fields -> must preserve them all.
    await wrapper.find('button[aria-label="Edit release profile"]').trigger('click');
    await flushPromises();
    const form = document.body.querySelector('#release-profile-form')!;
    form.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(qualityApi.updateReleaseProfile).toHaveBeenCalledWith('7', {
      name: 'Anime Subs',
      enabled: true,
      media_type: 'anime',
      required: ['SubsPlease'],
      ignored: ['CAM'],
      indexer_id: '2',
      tag_ids: ['1'],
    });
    wrapper.unmount();
  });

  it('DelayProfileFormModal disables Save when both protocols are unchecked and quality lib exposes Phase 0 condition types', async () => {
    const { default: DelayProfileFormModal } = await import(
      '@/components/settings/DelayProfileFormModal.vue'
    );
    const { CONDITION_TYPE_OPTIONS } = await import('@/lib/quality');
    expect(CONDITION_TYPE_OPTIONS.some((o) => o.value === 'language_except')).toBe(true);
    expect(CONDITION_TYPE_OPTIONS.some((o) => o.value === 'release_type')).toBe(true);

    const wrapper = mount(DelayProfileFormModal, {
      props: { open: true, editing: null, tags: [] },
      attachTo: document.body,
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    const checkboxes = Array.from(dialog.querySelectorAll('input[type="checkbox"]')) as HTMLInputElement[];
    const usenetCb = checkboxes.find((c) => c.parentElement?.textContent?.includes('Enable Usenet'));
    const torrentCb = checkboxes.find((c) => c.parentElement?.textContent?.includes('Enable Torrent'));
    expect(usenetCb).toBeDefined();
    expect(torrentCb).toBeDefined();
    usenetCb!.click();
    torrentCb!.click();
    await flushPromises();

    const saveBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Save Delay Profile'),
    ) as HTMLButtonElement | undefined;
    expect(saveBtn?.disabled).toBe(true);
    expect(dialog.textContent).toContain('At least one protocol (Usenet or Torrent) must remain enabled.');
    wrapper.unmount();
  });
});

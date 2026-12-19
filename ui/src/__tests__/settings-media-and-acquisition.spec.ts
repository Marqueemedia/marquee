import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';

vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>();
  return {
    ...actual,
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useRoute: () => ({ path: '/settings', query: {}, params: {} }),
  };
});
import GeneralSettingsView from '@/views/settings/GeneralSettingsView.vue';
import LibrariesSettingsView from '@/views/settings/LibrariesSettingsView.vue';
import MediaManagementSettingsView from '@/views/settings/MediaManagementSettingsView.vue';
import QualitySettingsView from '@/views/settings/QualitySettingsView.vue';
import IndexersSettingsView from '@/views/settings/IndexersSettingsView.vue';
import DownloadsSettingsView from '@/views/settings/DownloadsSettingsView.vue';
import TagsSettingsView from '@/views/settings/TagsSettingsView.vue';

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
  getMediaManagementConfig: vi.fn().mockResolvedValue({
    rename_movies: true,
    rename_episodes: true,
    replace_illegal_characters: true,
    colon_replacement: 'smart',
    multi_episode_style: 'prefixed_range',
    movie_file_format: '{Movie Title} ({Release Year})',
    movie_folder_format: '{Movie Title} ({Release Year})',
    standard_episode_format: '{Series Title} - S{Season:00}E{Episode:00}',
    anime_episode_format: '{Series Title} - {Absolute:000}',
    daily_episode_format: '{Series Title} - {Air-Date}',
    series_folder_format: '{Series Title}',
    season_folder_format: 'Season {Season:00}',
    specials_folder_format: 'Specials',
    read_only_mode: false,
    recycle_bin_path: '/media/.recycle',
    recycle_bin_cleanup_days: 7,
    minimum_free_space_mb: 100,
    extra_file_extensions: ['srt', 'ass'],
    use_hardlinks: true,
    use_ffprobe: true,
    import_extra_files: true,
    unmonitor_deleted_media: false,
    delete_empty_folders: true,
    create_empty_folders: false,
    set_permissions: false,
    chmod_file: '644',
    chmod_folder: '755',
  }),
  putMediaManagementConfig: vi.fn().mockImplementation((b) => Promise.resolve(b)),
  getHygienePolicy: vi.fn().mockResolvedValue({
    block_no_video_torrents: true,
    blocked_extensions: ['.exe', '.iso'],
    blocked_filename_patterns: ['*codec*setup*'],
    allowed_patterns: [],
    block_packed_archives: false,
    packed_archive_wait_mins: 45,
  }),
  putHygienePolicy: vi.fn().mockImplementation((b) => Promise.resolve(b)),
  listImportExclusions: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 100, has_more: false }),
  getNamingReference: vi.fn().mockResolvedValue({
    ffprobe_available: true,
    read_only_env_locked: false,
    tokens: [
      { token: '{Movie Title}', category: 'movie', description: 'Movie title', example: 'Dune - Part Two' },
      { token: '{MediaInfo VideoDynamicRangeType}', category: 'media', description: 'HDR/DV format (DV, HDR10, HDR10+)', example: 'DV HDR10' },
      { token: '{Custom Formats}', category: 'media', description: 'Matched Custom Formats marked for renaming', example: 'IMAX Enhanced' },
      { token: '{Absolute:000}', category: 'tv', description: 'Zero-padded anime absolute number', example: '012' },
    ],
    presets: {
      trash: {
        rename_movies: true,
        rename_episodes: true,
        replace_illegal_characters: true,
        colon_replacement: 'smart',
        multi_episode_style: 'prefixed_range',
        movie_folder_format: '{Movie Title} ({Release Year}) {tmdb-{TmdbId}}',
        movie_file_format: '{Movie Title} ({Release Year}) {edition-{Edition}} [{Quality Full}][{MediaInfo VideoDynamicRangeType}]-{Release Group}',
        series_folder_format: '{Series Title} ({Series Year}) {tmdb-{TmdbId}}',
        season_folder_format: 'Season {Season:00}',
        specials_folder_format: 'Specials',
        standard_episode_format: '{Series Title} - S{Season:00}E{Episode:00} - {Episode Title} [{Quality Full}]-{Release Group}',
        daily_episode_format: '{Series Title} - {Air-Date} - {Episode Title} [{Quality Full}]-{Release Group}',
        anime_episode_format: '{Series Title} - S{Season:00}E{Episode:00} - {Absolute:000} - {Episode Title}',
      },
      plex: {
        rename_movies: true,
        rename_episodes: true,
        replace_illegal_characters: true,
        colon_replacement: 'smart',
        multi_episode_style: 'prefixed_range',
        movie_folder_format: '{Movie Title} ({Release Year}) {tmdb-{TmdbId}}',
        movie_file_format: '{Movie Title} ({Release Year}) {edition-{Edition}}',
        series_folder_format: '{Series Title} ({Series Year}) {tmdb-{TmdbId}}',
        season_folder_format: 'Season {Season:00}',
        specials_folder_format: 'Specials',
        standard_episode_format: '{Series Title} - S{Season:00}E{Episode:00} - {Episode Title}',
        daily_episode_format: '{Series Title} - {Air-Date} - {Episode Title}',
        anime_episode_format: '{Series Title} - S{Season:00}E{Episode:00} - {Absolute:000} - {Episode Title}',
      },
      jellyfin: {
        rename_movies: true,
        rename_episodes: true,
        replace_illegal_characters: true,
        colon_replacement: 'smart',
        multi_episode_style: 'prefixed_range',
        movie_folder_format: '{Movie Title} ({Release Year}) [tmdbid-{TmdbId}]',
        movie_file_format: '{Movie Title} ({Release Year}) [{Quality Full}][{MediaInfo VideoCodec}]',
        series_folder_format: '{Series Title} ({Series Year}) [tmdbid-{TmdbId}]',
        season_folder_format: 'Season {Season:00}',
        specials_folder_format: 'Season 00',
        standard_episode_format: '{Series Title} S{Season:00}E{Episode:00} {Episode Title} [{Quality Full}]',
        daily_episode_format: '{Series Title} {Air-Date} {Episode Title}',
        anime_episode_format: '{Series Title} S{Season:00}E{Episode:00} - {Absolute:000} {Episode Title}',
      },
    },
  }),
  previewNaming: vi.fn().mockResolvedValue({
    movie_folder: 'Dune - Part Two (2024) {tmdb-693134}',
    movie_file: 'Dune - Part Two (2024).mkv',
    series_folder: 'Breaking Bad (2008)',
    season_folder: 'Season 01',
    specials_folder: 'Specials',
    standard_episode: 'Breaking Bad - S01E05 - Ozymandias.mkv',
    multi_episode: 'Breaking Bad - S01E01-E03 - Pilot.mkv',
    daily_episode: 'The Daily Show - 2024-05-01 - Episode.mkv',
    anime_episode: 'Frieren - S01E12 - 012 - A Real Hero.mkv',
  }),
  cleanupRecycleBin: vi.fn(),
  removeImportExclusion: vi.fn(),
  applyOrganize: vi.fn().mockResolvedValue({ job_id: '51' }),
  previewOrganizeBulk: vi.fn().mockResolvedValue({
    total_targets_scanned: 3120,
    targets_needing_rename: 2,
    files_to_rename: 3,
    clean_targets: 3118,
    total: 2,
    page: 1,
    page_size: 50,
    has_more: false,
    items: [
      {
        version_target_id: '101',
        media_item_id: '11',
        library_id: '1',
        media_type: 'movie',
        title: 'Arrival',
        year: 2016,
        label: 'Default',
        total_files: 1,
        changed_files: 1,
        items: [
          {
            media_file_id: '1001',
            current_relative_path: 'arrival.raw.mkv',
            proposed_relative_path: 'Arrival (2016).mkv',
            changed: true,
          },
        ],
      },
      {
        version_target_id: '102',
        media_item_id: '12',
        library_id: '1',
        media_type: 'movie',
        title: 'Dune',
        year: 2021,
        label: 'Default',
        total_files: 1,
        changed_files: 1,
        items: [
          {
            media_file_id: '1002',
            current_relative_path: 'dune.raw.mkv',
            proposed_relative_path: 'Dune (2021).mkv',
            changed: true,
          },
        ],
      },
    ],
  }),
  applyOrganizeBulk: vi.fn().mockResolvedValue({ job_id: '900' }),
}));

vi.mock('@/api/system', () => ({
  listJobs: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50, has_more: false }),
  getJob: vi.fn().mockResolvedValue({ id: '900', kind: 'organize_apply_bulk', state: 'completed', result: null }),
  cancelJob: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'UHD Bluray + WEB',
      media_type: 'movie',
      mode: 'advanced',
      cutoff_quality: 'Bluray-2160p',
      upgrade_allowed: true,
      min_format_score: 0,
      cutoff_format_score: 10000,
      min_upgrade_increment: 1,
      qualities: [],
      format_scores: {},
      source: 'user',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listCustomFormats: vi.fn().mockResolvedValue([]),
  listQualityDefinitions: vi.fn().mockResolvedValue([
    {
      id: '1',
      quality_name: 'Bluray-1080p',
      title: '1080p Blu-ray',
      min_mb_per_min: 30,
      max_mb_per_min: 200,
      preferred_mb_per_min: 100,
    },
  ]),
  listAnimePresets: vi.fn().mockResolvedValue([]),
  getSimpleCatalog: vi.fn().mockResolvedValue({
    version: 1,
    movie_stages: [
      {
        id: '1080p_web',
        label: '1080p WEB-DL',
        short_label: '1080p WEB',
        hint: 'Streaming release',
        canonical: 'WEBDL-1080p',
        tiers: ['WEBDL-1080p', 'WEBRip-1080p'],
        group: 'WEB 1080p',
      },
      {
        id: '1080p_bluray',
        label: '1080p Blu-ray',
        short_label: '1080p Disc',
        hint: 'Physical disc encode & remux',
        canonical: 'Bluray-1080p',
        tiers: ['Remux-1080p', 'Bluray-1080p'],
        group: 'Bluray 1080p',
      },
    ],
    tv_stages: [],
    movie_presets: [],
    tv_presets: [],
    quick_fill_templates: [],
    anime_presets: [],
    size_strategies: [
      {
        key: 'compact',
        name: 'Compact',
        badge: 'Space Saver',
        tagline: 'Tighter ceilings tuned for smaller NAS pools.',
        tiers: [
          { name: 'Bluray-1080p', min_mb_per_min: 15, max_mb_per_min: 85 },
        ],
      },
    ],
  }),
  cloneSimpleProfileToAdvanced: vi.fn(),
  getQualitySyncSettings: vi.fn().mockResolvedValue({ github_token_configured: false }),
  updateQualitySyncSettings: vi.fn().mockResolvedValue({ github_token_configured: false }),
  getBadGroupsFeed: vi.fn().mockResolvedValue({
    source: 'trash',
    groups: ['YTS', 'MeGusta'],
    custom_url: null,
    last_synced_at: null,
    last_error: null,
  }),
  updateBadGroupsFeed: vi.fn(),
  refreshBadGroupsFeed: vi.fn(),
  simulateQualityProfile: vi.fn().mockResolvedValue({
    summary: {
      narrative: 'Grabs 4K Blu-ray and upgrades automatically.',
      will_download: ['4K Blu-ray'],
      will_block: ['CAM / Workprint'],
      upgrade_story: 'Upgrades up to 4K Blu-ray.',
    },
    best_pick: null,
    releases: [],
    effective_cutoff_format_score: 0,
  }),
  updateQualityDefinition: vi.fn(),
  listQualityTiers: vi.fn().mockResolvedValue([]),
  listSyncSources: vi.fn().mockResolvedValue([]),
  listReleaseProfiles: vi.fn().mockResolvedValue([]),
  listDelayProfiles: vi.fn().mockResolvedValue([]),
  createQualityProfile: vi.fn(),
  updateQualityProfile: vi.fn(),
  deleteQualityProfile: vi.fn(),
  createCustomFormat: vi.fn(),
  updateCustomFormat: vi.fn(),
  deleteCustomFormat: vi.fn(),
  applyQualitySizePreset: vi.fn().mockResolvedValue([]),
  createSyncSource: vi.fn(),
  updateSyncSource: vi.fn(),
  deleteSyncSource: vi.fn(),
  runSyncSource: vi.fn(),
  importRawQualityPayload: vi.fn(),
  listQualityCatalog: vi.fn().mockResolvedValue([]),
  importQualityCatalog: vi.fn(),
  evaluateRelease: vi.fn(),
  createReleaseProfile: vi.fn(),
  updateReleaseProfile: vi.fn(),
  deleteReleaseProfile: vi.fn(),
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
      source: 'prowlarr',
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
    sync_download_clients: false,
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

describe('Settings — Media & Acquisition', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('renders GeneralSettingsView with derived OIDC & Plex/Forward-Auth endpoints', async () => {
    const wrapper = mount(GeneralSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    const diagTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Proxy & Auth Diagnostics'));
    expect(diagTab).toBeTruthy();
    await diagTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('https://marquee.example.com/auth/oidc/callback');
    expect(wrapper.text()).toContain('https://marquee.example.com/login');
    expect(wrapper.text()).not.toContain('https://marquee.example.com/api/v3');
    expect(wrapper.text()).not.toContain('Automation & Scoring');
  });

  it('renders LibrariesSettingsView with libraries and root folders', async () => {
    const wrapper = mount(LibrariesSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Movies 4K');
    expect(wrapper.text()).toContain('/media/movies');
  });

  it('renders MediaManagementSettingsView naming templates, presets, and expandable all-tokens reference', async () => {
    const wrapper = mount(MediaManagementSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.text()).toContain('NAMING TEMPLATES');
    expect(wrapper.text()).toContain('TRaSH Recommended');
    expect(wrapper.text()).toContain('Plex Standard');
    expect(wrapper.text()).toContain('Jellyfin / Emby');
    expect(wrapper.text()).toContain('Specials Folder Format');
    expect(wrapper.text()).toContain('Daily Episode Format');
    expect(wrapper.text()).toContain('Show All Tokens (4)');
    expect(wrapper.text()).not.toContain('Matched Custom Formats marked for renaming');

    // Expand all tokens drawer
    const toggleBtn = wrapper.findAll('button').find((b) => b.text().includes('Show All Tokens'));
    expect(toggleBtn).toBeDefined();
    await toggleBtn!.trigger('click');
    expect(wrapper.text()).toContain('Matched Custom Formats marked for renaming');

    // Click a token to insert it into active field (default: movie_file_format)
    const cfBtn = wrapper.findAll('button').find((b) => b.text().includes('{Custom Formats}'));
    expect(cfBtn).toBeDefined();
    await cfBtn!.trigger('click');
    const movieFileInput = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Movie File Format'))!
      .find('input');
    expect((movieFileInput.element as HTMLInputElement).value).toContain('{Custom Formats}');

    // Apply Jellyfin preset and verify folder format updates
    const jellyfinBtn = wrapper.findAll('button').find((b) => b.text().includes('Jellyfin / Emby'));
    expect(jellyfinBtn).toBeDefined();
    await jellyfinBtn!.trigger('click');
    const movieFolderInput = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Movie Folder Format'))!
      .find('input');
    expect((movieFolderInput.element as HTMLInputElement).value).toBe('{Movie Title} ({Release Year}) [tmdbid-{TmdbId}]');

    // Switch to Importing & Safety tab and verify v1 file handling features
    const importingTab = wrapper.findAll('button').find((b) => b.text().includes('Importing & Safety'));
    expect(importingTab).toBeDefined();
    await importingTab!.trigger('click');
    expect(wrapper.text()).toContain('FILE HANDLING, HARDLINKS & IMPORT SAFETY');
    expect(wrapper.text()).toContain('Installed');
    expect(wrapper.text()).toContain('Create Empty Media Folders');
    expect(wrapper.text()).toContain('Set Unix Permissions (chmod)');

    // Folder chmod starts disabled until Set Unix Permissions is checked
    const folderChmodInput = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Folder chmod'))!
      .find('input');
    expect((folderChmodInput.element as HTMLInputElement).disabled).toBe(true);
    const setPermsCheckbox = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Set Unix Permissions (chmod)'))!
      .find('input');
    await setPermsCheckbox.setValue(true);
    expect((folderChmodInput.element as HTMLInputElement).disabled).toBe(false);

    // Clearing Recycle Bin path shows the unconfigured warning callout
    const recycleInput = wrapper.find('input[placeholder="/media/.recycle"]');
    await recycleInput.setValue('');
    expect(wrapper.text()).toContain('Recycle Bin is not configured.');
  });

  it('MediaManagementSettingsView preserves recycle_bin_cleanup_days = 0 and normalizes cleared minimum_free_space_mb', async () => {
    const mmApi = await import('@/api/mediaManagement');
    vi.mocked(mmApi.putMediaManagementConfig).mockClear();

    const wrapper = mount(MediaManagementSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    const importingTab = wrapper.findAll('button').find((b) => b.text().includes('Importing & Safety'));
    expect(importingTab).toBeDefined();
    await importingTab!.trigger('click');
    await flushPromises();

    // Set recycle_bin_cleanup_days to 0 ("keep indefinitely") and clear minimum_free_space_mb
    const cleanupDaysInput = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Recycle Bin Cleanup (Days)'))!
      .find('input');
    await cleanupDaysInput.setValue('0');

    const minFreeInput = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Minimum Free Space (MB)'))!
      .find('input');
    await minFreeInput.setValue('');

    const form = wrapper.find('form');
    await form.trigger('submit');
    await flushPromises();

    expect(mmApi.putMediaManagementConfig).toHaveBeenCalledTimes(1);
    expect(mmApi.putMediaManagementConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        recycle_bin_cleanup_days: 0,
        minimum_free_space_mb: 100,
      }),
    );

    // Explicitly setting minimum_free_space_mb to 0 disables the check and must not fall back to 100
    vi.mocked(mmApi.putMediaManagementConfig).mockClear();
    await minFreeInput.setValue('0');
    await form.trigger('submit');
    await flushPromises();

    expect(mmApi.putMediaManagementConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        recycle_bin_cleanup_days: 0,
        minimum_free_space_mb: 0,
      }),
    );
  });

  it('Bulk Organize tab uses server-side paginated preview, tracks exclusions, and queues a single cancellable bulk job', async () => {
    const mmApi = await import('@/api/mediaManagement');
    const sysApi = await import('@/api/system');
    vi.mocked(mmApi.previewOrganizeBulk).mockClear();
    vi.mocked(mmApi.applyOrganizeBulk).mockClear();
    vi.mocked(sysApi.cancelJob).mockClear();

    const wrapper = mount(MediaManagementSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    const organizeTab = wrapper.findAll('button').find((b) => b.text().includes('Bulk Organize'));
    expect(organizeTab).toBeDefined();
    await organizeTab!.trigger('click');
    await flushPromises();

    expect(mmApi.previewOrganizeBulk).toHaveBeenCalledWith(
      expect.objectContaining({
        library_id: null,
        only_changed: true,
        page: 1,
        page_size: 50,
      }),
      expect.any(AbortSignal),
    );
    expect(wrapper.text()).toContain('3,120');
    expect(wrapper.text()).toContain('Arrival');
    expect(wrapper.text()).toContain('Dune');
    expect(wrapper.text()).toContain('Rename All (2)');

    // Exclude Dune from the bulk run
    const duneCheckbox = wrapper.find('input[aria-label="Include Dune in bulk rename"]');
    expect(duneCheckbox.exists()).toBe(true);
    await duneCheckbox.trigger('change');
    expect(wrapper.text()).toContain('Excluded 1');
    expect(wrapper.text()).toContain('Rename All (1)');

    // Queue single bulk organize job (requires confirmation)
    const renameAllBtn = wrapper.findAll('button').find((b) => b.text().includes('Rename All (1)'));
    expect(renameAllBtn).toBeDefined();
    await renameAllBtn!.trigger('click');
    await flushPromises();

    expect(mmApi.applyOrganizeBulk).not.toHaveBeenCalled();
    const confirmRenameBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmRenameBtn).not.toBeNull();
    confirmRenameBtn!.click();
    await flushPromises();

    expect(mmApi.applyOrganizeBulk).toHaveBeenCalledWith({
      library_id: null,
      search: null,
      exclude_target_ids: ['102'],
    });
    expect(wrapper.text()).toContain('Bulk organize job #900 queued');

    // Live progress banner shows Cancel button that confirms before calling cancelJob('900')
    const cancelBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Cancel');
    expect(cancelBtn).toBeDefined();
    await cancelBtn!.trigger('click');
    await flushPromises();
    expect(sysApi.cancelJob).not.toHaveBeenCalled();

    const confirmCancelBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmCancelBtn).not.toBeNull();
    confirmCancelBtn!.click();
    await flushPromises();
    expect(sysApi.cancelJob).toHaveBeenCalledWith('900');
    wrapper.unmount();
  });

  it('renders QualitySettingsView with outcome banner, stances, and live simulator', async () => {
    const wrapper = mount(QualitySettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.text()).toContain('UHD Bluray + WEB');
    expect(wrapper.text()).toContain('Grabs 4K Blu-ray and upgrades automatically.');
    expect(wrapper.text()).toContain('LIVE RELEASE SIMULATOR');
  });

  it('renders Simple Mode with Step 1 Global Size Strategy, Step 2 lifecycle with approximate file size ranges, and Steps 3-4', async () => {
    const qualityApi = await import('@/api/quality');
    vi.mocked(qualityApi.listQualityProfiles).mockResolvedValueOnce([
      {
        id: '2',
        name: '1080p Movies',
        media_type: 'movie',
        mode: 'simple',
        cutoff_quality: 'Bluray-1080p',
        upgrade_allowed: true,
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: [
          { name: 'Bluray-1080p', allowed: true },
          { name: 'WEBDL-1080p', allowed: true },
        ],
        format_scores: {},
        simple_config: {
          enabled: true,
          codec: 'any',
          language: 'english_prefer',
          prefer_hdr: true,
          avoid_incompatible: true,
          prefer_surround: false,
          block_junk: true,
          block_known_bad_groups: true,
          avoid_groups: [],
          prefer_groups: [],
          anime_preset: null,
          prefer_seadex: false,
        },
        source: 'user',
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ]);
    vi.mocked(qualityApi.applyQualitySizePreset).mockResolvedValueOnce([
      {
        id: '1',
        quality_name: 'Bluray-1080p',
        title: '1080p Blu-ray',
        min_mb_per_min: 15,
        max_mb_per_min: 85,
        preferred_mb_per_min: 50,
      },
    ]);

    const wrapper = mount(QualitySettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    expect(wrapper.text()).toContain('STEP 1');
    expect(wrapper.text()).toContain('GLOBAL SIZE STRATEGY');
    expect(wrapper.text()).toContain('STEP 2');
    expect(wrapper.text()).toContain('MOVIE QUALITY LIFECYCLE');
    expect(wrapper.text()).toContain('STEP 3');
    expect(wrapper.text()).toContain('STEP 4');
    // 30 MB/min * 120m = 3.5 GB, 200 MB/min * 120m = 23.4 GB
    expect(wrapper.text()).toContain('≈ 3.5 GB – 23.4 GB');

    const compactBtn = wrapper.findAll('button').find((b) => b.text().includes('Compact'));
    expect(compactBtn).toBeDefined();
    await compactBtn!.trigger('click');
    await flushPromises();

    // Global size strategy overwrites DB definitions — requires confirmation
    expect(qualityApi.applyQualitySizePreset).not.toHaveBeenCalled();
    const confirmStrategyBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmStrategyBtn).not.toBeNull();
    confirmStrategyBtn!.click();
    await flushPromises();

    expect(qualityApi.applyQualitySizePreset).toHaveBeenCalledWith({ preset: 'compact' });
    // 15 MB/min * 120m = 1.8 GB, 85 MB/min * 120m = 10.0 GB
    expect(wrapper.text()).toContain('≈ 1.8 GB – 10.0 GB');
    wrapper.unmount();
  });

  it('renders IndexersSettingsView indexers list and search automation tab', async () => {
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
    expect(wrapper.text()).toContain('Search & Automation');

    // Switch to Search & Automation and confirm Protocol Preference was moved to Delay Profiles
    const autoTab = wrapper.findAll('button').find((b) => b.text().includes('Search & Automation'));
    await autoTab!.trigger('click');
    expect(wrapper.text()).toContain('RSS SYNC, SWEEP CADENCE');
    expect(wrapper.text()).not.toContain('Protocol Preference');
  });

  it('renders Delay Profiles tab with Global Hybrid Protocol Preference, profile boxes, and full-parity modal', async () => {
    const qualityApi = await import('@/api/quality');
    const settingsApi = await import('@/api/settings');
    vi.mocked(qualityApi.listDelayProfiles).mockResolvedValue([
      {
        id: '1',
        name: 'Default',
        priority: 100,
        enabled: true,
        is_default: true,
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

    const wrapper = mount(IndexersSettingsView, {
      attachTo: document.body,
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const delayTab = wrapper.findAll('button').find((b) => b.text().includes('Delay Profiles'));
    await delayTab!.trigger('click');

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
      tag_ids: [],
      source: 'prowlarr',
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
    expect(wrapper.text()).toContain('Prowlarr Sync');
    expect(wrapper.text()).toContain('Manual');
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

  it('renders dedicated TagsSettingsView with existing tags', async () => {
    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: 'u1',
        username: 'admin',
        email: null,
        roles: ['Admin'],
        permissions: ['system.settings', 'library.manage', 'library.delete'],
        read_only_mode: false,
      },
    });
    const wrapper = mount(TagsSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.text()).toContain('uhd');
    expect(wrapper.text()).toContain('Add Tag');
  });

  it('renders Download Hygiene Policy inside DownloadsSettingsView Download Handling tab', async () => {
    const mmApi = await import('@/api/mediaManagement');
    const wrapper = mount(DownloadsSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    const handlingTab = wrapper.findAll('button').find((b) => b.text().includes('Download Handling'));
    expect(handlingTab).toBeDefined();
    await handlingTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('DOWNLOAD HYGIENE POLICY');
    expect(wrapper.text()).toContain('Min Speed Floor');
    expect(wrapper.text()).toContain('Max ETA Ceiling');
    expect(wrapper.text()).toContain('H&R Progress Guard');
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
});

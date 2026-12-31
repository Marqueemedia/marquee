/**
 * Settings view specs covering General, Libraries, Media Management, Quality, and Tags.
 */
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
    metadata_nfo_enabled: false,
    metadata_nfo_movies: true,
    metadata_nfo_series: true,
    metadata_nfo_episodes: true,
    metadata_artwork_enabled: false,
    metadata_artwork_movies: true,
    metadata_artwork_series: true,
    metadata_artwork_seasons: true,
    metadata_artwork_overwrite: false,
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
  triggerArtworkSync: vi.fn().mockResolvedValue({ job_id: 'job-art-1' }),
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

describe('Settings — Media, Quality & Tags', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('renders GeneralSettingsView with derived OIDC & Plex/Forward-Auth endpoints', async () => {
    const wrapper = mount(GeneralSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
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

  it('renders LibrariesSettingsView with libraries, root folders, and Tags tab', async () => {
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
    const wrapper = mount(LibrariesSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Movies 4K');
    expect(wrapper.text()).toContain('/media/movies');

    const tagsTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Tags'));
    expect(tagsTab).toBeTruthy();
    await tagsTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('uhd');
    expect(wrapper.text()).toContain('Add Tag');
  });

  it('renders MediaManagementSettingsView naming templates, presets, and expandable all-tokens reference', async () => {
    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: '1',
        username: 'admin',
        email: null,
        permissions: ['system.settings', 'library.manage'],
        roles: ['Admin'],
        read_only_mode: false,
      },
    });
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

    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: '1',
        username: 'admin',
        email: null,
        permissions: ['system.settings', 'library.manage'],
        roles: ['Admin'],
        read_only_mode: false,
      },
    });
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

  it('Local Artwork Sidecars toggles sub-options, saves config, and triggers Artwork Sync', async () => {
    const mmApi = await import('@/api/mediaManagement');
    const sysApi = await import('@/api/system');
    vi.mocked(mmApi.putMediaManagementConfig).mockClear();
    vi.mocked(sysApi.triggerArtworkSync).mockClear();

    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: '1',
        username: 'admin',
        email: null,
        permissions: ['system.settings', 'library.manage'],
        roles: ['Admin'],
        read_only_mode: false,
      },
    });
    const wrapper = mount(MediaManagementSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    const importingTab = wrapper.findAll('button').find((b) => b.text().includes('Importing & Safety'));
    expect(importingTab).toBeDefined();
    await importingTab!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).not.toContain('Overwrite existing artwork files');

    const masterCheckbox = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Write Local Artwork Sidecars'))!
      .find('input[type="checkbox"]');
    await masterCheckbox.setValue(true);
    await flushPromises();

    expect(wrapper.text()).toContain('Movies (poster, fanart, banner, clearlogo)');
    expect(wrapper.text()).toContain('TV Series (poster, fanart, banner, clearlogo)');
    expect(wrapper.text()).toContain('Season Posters (seasonXX-poster.jpg)');
    expect(wrapper.text()).toContain('Overwrite existing artwork files');

    const overwriteCheckbox = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Overwrite existing artwork files'))!
      .find('input[type="checkbox"]');
    await overwriteCheckbox.setValue(true);

    // Sync button stays disabled while unsaved changes exist.
    const syncBtnBefore = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Sync Existing Library Artwork'));
    expect(syncBtnBefore).toBeDefined();
    expect(syncBtnBefore!.attributes('disabled')).toBeDefined();

    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(mmApi.putMediaManagementConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        metadata_artwork_enabled: true,
        metadata_artwork_movies: true,
        metadata_artwork_series: true,
        metadata_artwork_seasons: true,
        metadata_artwork_overwrite: true,
      }),
    );

    const syncBtnAfter = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Sync Existing Library Artwork'));
    expect(syncBtnAfter!.attributes('disabled')).toBeUndefined();
    await syncBtnAfter!.trigger('click');
    await flushPromises();

    expect(sysApi.triggerArtworkSync).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Artwork sidecar sync queued.');
  });

  it('Bulk Organize tab uses server-side paginated preview, tracks exclusions, and queues a single cancellable bulk job', async () => {
    const mmApi = await import('@/api/mediaManagement');
    const sysApi = await import('@/api/system');
    vi.mocked(mmApi.previewOrganizeBulk).mockClear();
    vi.mocked(mmApi.applyOrganizeBulk).mockClear();
    vi.mocked(sysApi.cancelJob).mockClear();

    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: '1',
        username: 'admin',
        email: null,
        permissions: ['system.settings', 'library.manage'],
        roles: ['Admin'],
        read_only_mode: false,
      },
    });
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

  it('renders QualitySettingsView media-first tabs, opens inline editor, and shows Release & Delay under Advanced Rules', async () => {
    const wrapper = mount(QualitySettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.text()).toContain('Movies');
    expect(wrapper.text()).toContain('TV & Daily');
    expect(wrapper.text()).toContain('Anime');
    expect(wrapper.text()).toContain('Community Sync');
    expect(wrapper.text()).toContain('Advanced Rules');
    expect(wrapper.text()).toContain('UHD Bluray + WEB');
    expect(wrapper.text()).toContain('Import TRaSH / Dictionarry…');
    expect(wrapper.text()).toContain('New Movie Profile');

    const editBtn = wrapper.findAll('button').find((b) => b.text().includes('Edit'));
    expect(editBtn).toBeTruthy();
    await editBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Back to Movies');
    expect(wrapper.text()).toContain('Grabs 4K Blu-ray and upgrades automatically.');
    expect(wrapper.text()).toContain('LIVE RELEASE SIMULATOR');

    const advancedTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Advanced Rules'));
    expect(advancedTab).toBeTruthy();
    await advancedTab!.trigger('click');
    await flushPromises();

    const rulesTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Release & Delay'));
    expect(rulesTab).toBeTruthy();
    await rulesTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Release Profiles');
    expect(wrapper.text()).toContain('Delay Profiles');
  });

  it('renders Simple Mode with per-profile File Size Target (zero global overwrite), lifecycle ranges, and Steps 3-4', async () => {
    const qualityApi = await import('@/api/quality');
    vi.mocked(qualityApi.listQualityProfiles).mockResolvedValueOnce([
      {
        id: '2',
        name: '1080p Movies',
        media_type: 'movie',
        language: 'any',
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
          archetype: 'movie',
          size_strategy: 'inherit',
          include_remux: false,
          preference_upgrade_mode: 'major_improvements',
          codec: 'smart',
          hdr_mode: 'neutral',
          block_av1: true,
          audio_mode: 'streaming_surround',
          primary_language: 'English',
          foreign_audio_policy: 'original_with_subs',
          edition_preference: 'any',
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

    const wrapper = mount(QualitySettingsView, { global: { plugins: [i18n] } });
    await flushPromises();
    const editBtn = wrapper.findAll('button').find((b) => b.text().includes('Edit'));
    expect(editBtn).toBeDefined();
    await editBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('STEP 1');
    expect(wrapper.text()).toContain('FILE SIZE TARGET');
    expect(wrapper.text()).toContain('THIS PROFILE ONLY');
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

    // Per-profile size strategy updates draft preview immediately with zero global overwrite
    expect(qualityApi.applyQualitySizePreset).not.toHaveBeenCalled();
    expect(document.body.querySelector('button[data-confirm]')).toBeNull();
    // 15 MB/min * 120m = 1.8 GB, 85 MB/min * 120m = 10.0 GB
    expect(wrapper.text()).toContain('≈ 1.8 GB – 10.0 GB');
    wrapper.unmount();
  });
});

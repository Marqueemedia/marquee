import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import MediaDetailView from '@/views/media/MediaDetailView.vue';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const getMediaMock = vi.fn();
const updateMediaItemMock = vi.fn().mockResolvedValue({});
const deleteMediaMock = vi.fn().mockResolvedValue(undefined);
const lookupMediaMock = vi.fn();
const rematchMediaItemMock = vi.fn();
const listTargetsMock = vi.fn();
const getTargetMock = vi.fn();
const deleteTargetMock = vi.fn().mockResolvedValue(undefined);
const automaticSearchMock = vi.fn();
const interactiveSearchMock = vi.fn();
const grabReleaseMock = vi.fn();
const listHistoryMock = vi.fn();
const previewOrganizeMock = vi.fn();
const applyOrganizeMock = vi.fn().mockResolvedValue({ job_id: '88' });
const applyMonitorPresetMock = vi.fn().mockResolvedValue({});
const assignFileEpisodesMock = vi.fn().mockResolvedValue(undefined);
const getQueueMock = vi.fn().mockResolvedValue([]);
const listDelayedGrabsMock = vi.fn().mockResolvedValue({
  items: [],
  total: 0,
  page: 1,
  page_size: 50,
  has_more: false,
});
const grabDelayedNowMock = vi.fn().mockResolvedValue({});
const cancelDelayedGrabMock = vi.fn().mockResolvedValue(undefined);
const removeQueueItemMock = vi.fn().mockResolvedValue(undefined);
const importFileMock = vi.fn().mockResolvedValue({ destination_path: '/movies/Dune (2021)/Dune.mkv' });

vi.mock('@/api/media', () => ({
  getMedia: (...args: unknown[]) => getMediaMock(...args),
  deleteMedia: (...args: unknown[]) => deleteMediaMock(...args),
  lookupMedia: (...args: unknown[]) => lookupMediaMock(...args),
  refreshMediaMetadata: vi.fn().mockResolvedValue({}),
  rematchMediaItem: (...args: unknown[]) => rematchMediaItemMock(...args),
  rescanMedia: vi.fn().mockResolvedValue({ job_id: '77' }),
  deleteMediaFile: vi.fn().mockResolvedValue({}),
  assignFileEpisodes: (...args: unknown[]) => assignFileEpisodesMock(...args),
  upsertMovie: vi.fn().mockResolvedValue({}),
  upsertSeries: vi.fn().mockResolvedValue({}),
  updateMediaItem: (...args: unknown[]) => updateMediaItemMock(...args),
  getAnimeMappings: vi.fn().mockResolvedValue(null),
}));

vi.mock('@/api/targets', () => ({
  listTargets: (...args: unknown[]) => listTargetsMock(...args),
  getTarget: (...args: unknown[]) => getTargetMock(...args),
  createTarget: vi.fn(),
  updateTarget: vi.fn(),
  deleteTarget: (...args: unknown[]) => deleteTargetMock(...args),
  applyMonitorPreset: (...args: unknown[]) => applyMonitorPresetMock(...args),
  setSeasonMonitoring: vi.fn().mockResolvedValue({}),
  setEpisodesMonitoring: vi.fn().mockResolvedValue({}),
}));

vi.mock('@/api/acquisition', () => ({
  automaticSearch: (...args: unknown[]) => automaticSearchMock(...args),
  interactiveSearch: (...args: unknown[]) => interactiveSearchMock(...args),
  grabRelease: (...args: unknown[]) => grabReleaseMock(...args),
  listHistory: (...args: unknown[]) => listHistoryMock(...args),
  getQueue: (...args: unknown[]) => getQueueMock(...args),
  listDelayedGrabs: (...args: unknown[]) => listDelayedGrabsMock(...args),
  grabDelayedNow: (...args: unknown[]) => grabDelayedNowMock(...args),
  cancelDelayedGrab: (...args: unknown[]) => cancelDelayedGrabMock(...args),
  removeQueueItem: (...args: unknown[]) => removeQueueItemMock(...args),
}));

vi.mock('@/api/mediaManagement', () => ({
  getMediaManagementConfig: vi.fn().mockResolvedValue({
    read_only_mode: false,
    recycle_bin_path: '/data/.recycle',
  }),
  previewOrganize: (...args: unknown[]) => previewOrganizeMock(...args),
  applyOrganize: (...args: unknown[]) => applyOrganizeMock(...args),
  importFile: (...args: unknown[]) => importFileMock(...args),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([{ id: '1', name: '4K Remux' }]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([{ id: '1', name: 'uhd' }]),
}));

const sampleMovie = {
  id: '42',
  media_type: 'movie',
  title: 'Dune',
  sort_title: 'dune',
  year: 2021,
  status: 'released',
  overview: 'A mythic and emotionally charged hero journey.',
  runtime_mins: 155,
  content_rating: 'PG-13',
  poster_url: null,
  backdrop_url: null,
  collection_id: null,
  original_language: 'en',
  last_metadata_sync_at: '2026-01-02T00:00:00Z',
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-02T00:00:00Z',
  genres: [{ id: '1', name: 'Sci-Fi' }],
  external_ids: [
    { provider: 'tmdb_movie', external_id: '438631' },
    { provider: 'imdb', external_id: 'tt1160419' },
  ],
  aliases: [],
  movie_details: {
    in_cinemas_date: '2021-10-22',
    digital_release_date: '2021-12-03',
    physical_release_date: '2022-01-11',
  },
  series_details: null,
  seasons: [],
};

const sampleTarget = {
  summary: {
    id: '100',
    media_item_id: '42',
    library_id: '1',
    root_folder_id: '1',
    label: '4K Remux',
    edition: 'IMAX',
    folder_path: '/movies/Dune (2021)',
    monitored: true,
    quality_profile_id: '1',
    minimum_availability: 'released',
    monitor_preset: 'all',
    use_season_folders: true,
    source_kind: 'manual',
    tag_ids: ['1'],
    file_count: 1,
    total_size_bytes: 64_000_000_000,
    available_episode_count: 0,
    monitored_episode_count: 0,
    missing_monitored_count: 0,
    best_resolution: '2160p',
    best_hdr: 'DV',
    cutoff_met: true,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  files: [
    {
      id: '500',
      version_target_id: '100',
      relative_path: 'Dune (2021) [Remux-2160p][DV][TrueHD Atmos 7.1]-FraMeSToR.mkv',
      original_filename: null,
      size_bytes: 64_000_000_000,
      resolution: '2160p',
      quality_source: 'Remux',
      quality_tier: 'Bluray-2160p Remux',
      hdr_format: 'DV',
      video_codec: 'HEVC',
      audio_codec: 'TrueHD Atmos',
      audio_channels: '7.1',
      release_group: 'FraMeSToR',
      edition: 'IMAX',
      custom_format_score: 2450,
      episode_ids: [],
      discovered_at: '2026-01-01T00:00:00Z',
    },
  ],
  episodes: [],
};

describe('MediaDetailView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    getMediaMock.mockReset().mockResolvedValue(sampleMovie);
    lookupMediaMock.mockReset().mockResolvedValue([]);
    rematchMediaItemMock.mockReset().mockResolvedValue(sampleMovie);
    listTargetsMock.mockReset().mockResolvedValue({
      items: [sampleTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockReset().mockResolvedValue(sampleTarget);
    automaticSearchMock.mockReset().mockResolvedValue({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 2,
      indexer_errors: [],
      releases: [],
      grabbed: 0,
      delayed: 0,
      grab_errors: [],
    });
    grabReleaseMock.mockReset().mockResolvedValue({ outcome: 'grabbed' });
    listHistoryMock.mockReset().mockResolvedValue({
      items: [],
      total: 0,
      page: 1,
      page_size: 25,
      has_more: false,
    });
    interactiveSearchMock.mockReset().mockResolvedValue({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      grabbed: 0,
      delayed: 0,
      grab_errors: [],
      releases: [
        {
          guid: 'rel-1',
          indexer_id: '1',
          indexer_name: 'BTN',
          protocol: 'torrent',
          title: 'Dune.2021.2160p.UHD.BluRay.REMUX.DV-FraMeSToR',
          download_url_redacted: 'https://example.invalid/dl/1',
          quality: 'Remux-2160p',
          quality_rank: 0,
          custom_format_score: 2500,
          matched_formats: [{ name: 'DV HDR10', score: 1500 }],
          accepted: true,
          rejection_reasons: [],
          flags: [],
          is_freeleech: true,
          is_blocklisted: false,
          is_season_pack: false,
          is_upgrade: false,
          matched_episode_ids: [],
          size_bytes: 65_000_000_000,
          seeders: 42,
          leechers: 7,
          peers: 49,
          age_hours: 12,
        },
      ],
    });
    previewOrganizeMock.mockReset().mockResolvedValue([
      {
        media_file_id: '500',
        current_relative_path: 'Dune.mkv',
        proposed_relative_path: 'Dune (2021).mkv',
        changed: true,
      },
    ]);
  });

  async function mountDetail(permissions?: string[], mediaId = '42') {
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/media/:id', component: MediaDetailView, props: true },
        { path: '/library/:id', component: { template: '<div />' } },
        { path: '/collections', component: { template: '<div />' } },
        { path: '/', component: { template: '<div />' } },
      ],
    });
    await router.push(`/media/${mediaId}`);
    await router.isReady();

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: permissions ?? [
        'library.view',
        'library.manage',
        'library.delete',
        'queue.view',
        'queue.manage',
        'system.settings',
      ],
      read_only_mode: false,
    };

    const shell = useShellStore();
    shell.libraries = [
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        is_default: true,
        root_folders: [{ id: '1', library_id: '1', path: '/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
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
    ];

    const wrapper = mount(MediaDetailView, {
      props: { id: mediaId },
      global: { plugins: [i18n, router] },
    });
    await flushPromises();
    return { wrapper, shell, router };
  }

  it('renders hero, version targets, owned file specs, and metadata rail', async () => {
    const { wrapper, shell } = await mountDetail();

    expect(wrapper.text()).toContain('Dune');
    expect(wrapper.text()).toContain('4K Remux');
    expect(wrapper.text()).toContain('FraMeSToR');
    expect(wrapper.text()).toContain('CF +2450');
    expect(wrapper.text()).toContain('TMDB #438631');
    expect(shell.pageContext).toEqual({ section: 'Movies', title: 'Dune' });
  });

  it('opens interactive release picker and displays scored releases', async () => {
    const { wrapper } = await mountDetail();
    const interactiveBtn = wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Interactive');
    expect(interactiveBtn).toBeDefined();

    await interactiveBtn!.trigger('click');
    await flushPromises();

    expect(interactiveSearchMock).toHaveBeenCalledWith(
      expect.objectContaining({ version_target_id: '100' }),
      expect.any(AbortSignal),
    );
    expect(document.body.textContent).toContain('Dune.2021.2160p.UHD.BluRay.REMUX.DV-FraMeSToR');
    expect(document.body.textContent).toContain('DV HDR10 (+1500)');
    expect(document.body.textContent).toContain('Seed / Leech');
    expect(document.body.textContent).toMatch(/42\s*\/\s*7/);
    wrapper.unmount();
  });

  it('displays unscored interactive search results when target has no quality profile', async () => {
    interactiveSearchMock.mockResolvedValueOnce({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: false,
      indexers_queried: 1,
      indexer_errors: [],
      releases: [
        {
          guid: 'rel-unscored',
          indexer_id: '1',
          indexer_name: 'BTN',
          protocol: 'torrent',
          title: 'Dune.2021.1080p.WEB-DL-GRP',
          download_url_redacted: 'https://example.invalid/dl/2',
          quality: 'WEBDL-1080p',
          quality_rank: null,
          custom_format_score: 0,
          matched_formats: [],
          accepted: true,
          rejection_reasons: [],
          flags: [],
          is_freeleech: false,
          is_blocklisted: false,
          is_season_pack: false,
          is_upgrade: false,
          matched_episode_ids: [],
          size_bytes: 8_000_000_000,
          seeders: 18,
          leechers: 4,
          peers: 22,
          age_hours: 6,
        },
      ],
    });

    const { wrapper } = await mountDetail();
    const interactiveBtn = wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Interactive');
    await interactiveBtn!.trigger('click');
    await flushPromises();

    expect(document.body.textContent).toContain('No quality profile · unscored');
    expect(document.body.textContent).toContain('Dune.2021.1080p.WEB-DL-GRP');
    expect(document.body.textContent).toMatch(/18\s*\/\s*4/);
    wrapper.unmount();
  });

  it('opens organize/rename drawer and shows proposed diff', async () => {
    const { wrapper } = await mountDetail();
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const organizeBtn = wrapper
      .findAll('button[role="menuitem"]')
      .find((b) => b.text().includes('Organize / Rename'));
    expect(organizeBtn).toBeDefined();

    await organizeBtn!.trigger('click');
    await flushPromises();

    expect(previewOrganizeMock).toHaveBeenCalledWith('100');
    expect(document.body.textContent).toContain('Dune (2021).mkv');
    wrapper.unmount();
  });

  it('hides version delete when only 1 version exists and deletes entire title from hero with safe default', async () => {
    deleteMediaMock.mockClear();
    const { wrapper, router } = await mountDetail();

    // Single version hides per-version delete button inside version menu
    await wrapper.find('button[aria-label="More version actions"]').trigger('click');
    expect(wrapper.find('button[aria-label="Delete version"]').exists()).toBe(false);

    // Top-right Title actions -> Delete Title opens Delete Title modal with safe default (deleteFiles = false)
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const heroDeleteBtn = wrapper.find('button[title="Delete title from library"]');
    expect(heroDeleteBtn.exists()).toBe(true);
    await heroDeleteBtn.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain("Delete 'Dune' from Library");
    const checkboxes = Array.from(dialog!.querySelectorAll('input[type="checkbox"]')) as HTMLInputElement[];
    expect(checkboxes[0].checked).toBe(false);
    expect(checkboxes[1].checked).toBe(false);

    const confirmBtn = Array.from(dialog!.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Delete Title'),
    );
    confirmBtn!.click();
    await flushPromises();

    expect(deleteMediaMock).toHaveBeenCalledWith('42', {
      deleteFiles: false,
      addImportExclusion: false,
    });
    expect(router.currentRoute.value.path).toBe('/library/1');
    wrapper.unmount();
  });

  it('shows per-version delete when 2+ versions exist and deletes only that version', async () => {
    deleteTargetMock.mockClear();
    const secondTarget = {
      ...sampleTarget,
      summary: { ...sampleTarget.summary, id: '101', label: '1080p WEB' },
      files: [],
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [sampleTarget.summary, secondTarget.summary],
      total: 2,
      page: 1,
      page_size: 25,
      has_more: false,
    });
    getTargetMock.mockImplementation((id: string) =>
      Promise.resolve(id === '101' ? secondTarget : sampleTarget),
    );

    const { wrapper } = await mountDetail();

    await wrapper.find('button[aria-label="More version actions"]').trigger('click');
    const versionDeleteBtn = wrapper.find('button[aria-label="Delete version"]');
    expect(versionDeleteBtn.exists()).toBe(true);
    await versionDeleteBtn.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain("Delete Version '4K Remux'");
    const confirmBtn = Array.from(dialog!.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Delete Version'),
    );
    confirmBtn!.click();
    await flushPromises();

    expect(deleteTargetMock).toHaveBeenCalledWith('100', { deleteFiles: false });
    wrapper.unmount();
  });

  it('shows folder path on single-version target card and uses Unmonitored instead of Paused', async () => {
    const unmonitoredTarget = {
      ...sampleTarget,
      summary: { ...sampleTarget.summary, monitored: false },
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [unmonitoredTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(unmonitoredTarget);

    const { wrapper } = await mountDetail();

    expect(wrapper.text()).toContain('/movies/Dune (2021)');
    expect(wrapper.text()).toContain('Dune (2021) [Remux-2160p][DV][TrueHD Atmos 7.1]-FraMeSToR.mkv');
    expect(wrapper.text()).toContain('Unmonitored');
    expect(wrapper.text()).not.toContain('Paused');
    wrapper.unmount();
  });

  it('hero Organize / Rename previews and applies across all versions while per-version Organize stays scoped', async () => {
    applyOrganizeMock.mockClear().mockResolvedValue({ job_id: '89' });
    const secondTarget = {
      ...sampleTarget,
      summary: { ...sampleTarget.summary, id: '101', label: '1080p WEB' },
      files: [
        {
          ...sampleTarget.files[0],
          id: '501',
          version_target_id: '101',
          relative_path: 'Dune.1080p.mkv',
        },
      ],
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [sampleTarget.summary, secondTarget.summary],
      total: 2,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockImplementation((id: string) =>
      Promise.resolve(id === '101' ? secondTarget : sampleTarget),
    );
    previewOrganizeMock.mockImplementation((targetId: string) => {
      if (targetId === '100') {
        return Promise.resolve([
          {
            media_file_id: '500',
            current_relative_path: 'Dune (2021) [Remux-2160p].mkv',
            proposed_relative_path: 'Dune (2021) [Remux-2160p].mkv',
            changed: false,
          },
        ]);
      }
      return Promise.resolve([
        {
          media_file_id: '501',
          current_relative_path: 'Dune.1080p.mkv',
          proposed_relative_path: 'Dune (2021) [WEBDL-1080p].mkv',
          changed: true,
        },
      ]);
    });

    const { wrapper } = await mountDetail();

    // Top-level Organize All Versions in Hero menu should check both versions
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const heroOrganizeBtn = wrapper
      .findAll('button[role="menuitem"]')
      .find((b) => b.text().includes('Organize All Versions'));
    expect(heroOrganizeBtn).toBeDefined();
    await heroOrganizeBtn!.trigger('click');
    await flushPromises();

    expect(previewOrganizeMock).toHaveBeenCalledWith('100');
    expect(previewOrganizeMock).toHaveBeenCalledWith('101');
    expect(document.body.textContent).toContain('All 2 versions');
    expect(document.body.textContent).toContain('Dune (2021) [WEBDL-1080p].mkv');

    const applyBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Apply Rename (1)'),
    );
    expect(applyBtn).toBeDefined();
    applyBtn!.click();
    await flushPromises();

    // Should prompt confirmation before modifying files on disk
    expect(applyOrganizeMock).not.toHaveBeenCalled();
    const confirmBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();

    // Only target 101 had a changed file
    expect(applyOrganizeMock).toHaveBeenCalledTimes(1);
    expect(applyOrganizeMock).toHaveBeenCalledWith('101');

    // Close drawer, then click per-version Organize in VersionTargetStrip (active target 100)
    const closeBtn = Array.from(document.body.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Close',
    );
    closeBtn!.click();
    await flushPromises();

    previewOrganizeMock.mockClear();
    await wrapper.find('button[aria-label="More version actions"]').trigger('click');
    const versionOrganizeBtn = wrapper
      .findAll('button[role="menuitem"]')
      .find((b) => b.text().includes('Organize / Rename'));
    expect(versionOrganizeBtn).toBeDefined();
    await versionOrganizeBtn!.trigger('click');
    await flushPromises();

    expect(previewOrganizeMock).toHaveBeenCalledTimes(1);
    expect(previewOrganizeMock).toHaveBeenCalledWith('100');
    wrapper.unmount();
  });

  it('supports multi-library ?target= selection, library badges, and multi-library Hero delete modal', async () => {
    deleteTargetMock.mockClear();
    deleteMediaMock.mockClear();

    const fourKTarget = {
      ...sampleTarget,
      summary: {
        ...sampleTarget.summary,
        id: '101',
        library_id: '2',
        root_folder_id: '2',
        label: '4K Movies',
        folder_path: 'Dune (2021)',
      },
      files: [],
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [sampleTarget.summary, fourKTarget.summary],
      total: 2,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockImplementation((id: string) =>
      Promise.resolve(id === '101' ? fourKTarget : sampleTarget),
    );

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/media/:id', component: MediaDetailView, props: true },
        { path: '/library/:id', component: { template: '<div />' } },
        { path: '/', component: { template: '<div />' } },
      ],
    });
    await router.push('/media/42?target=101');
    await router.isReady();

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['library.view', 'library.manage', 'library.delete', 'queue.manage', 'system.settings'],
      read_only_mode: false,
    };

    const shell = useShellStore();
    shell.libraries = [
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        is_default: true,
        root_folders: [{ id: '1', library_id: '1', path: '/mnt/media/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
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
      {
        id: '2',
        name: '4K Movies',
        media_type: 'movie',
        enabled: true,
        is_default: false,
        root_folders: [{ id: '2', library_id: '2', path: '/mnt/media/4k', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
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
    ];

    const wrapper = mount(MediaDetailView, {
      props: { id: '42' },
      global: { plugins: [i18n, router] },
    });
    await flushPromises();

    // ?target=101 selects 4K Movies copy and updates breadcrumb
    expect(shell.pageContext).toEqual({ section: '4K Movies', title: 'Dune' });
    expect(wrapper.text()).toContain('Movies');
    expect(wrapper.text()).toContain('4K Movies');
    expect(wrapper.text()).toContain('/mnt/media/4k/Dune (2021)');

    // Hero Delete opens multi-library scope modal defaulting to active copy only
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const heroDeleteBtn = wrapper.find('button[title="Delete title from library"]');
    await heroDeleteBtn.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain('Remove from 4K Movies only');
    expect(dialog?.textContent).toContain('Delete title from all libraries (2 versions)');

    const confirmBtn = Array.from(dialog!.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Remove Copy'),
    );
    confirmBtn!.click();
    await flushPromises();

    expect(deleteTargetMock).toHaveBeenCalledWith('101', { deleteFiles: false });
    expect(deleteMediaMock).not.toHaveBeenCalled();
    wrapper.unmount();
  });

  it('renders v1-style TV season & episode layout with filter, preset, spec strip, and air date pill', async () => {
    getMediaMock.mockResolvedValueOnce({
      id: '99',
      media_type: 'series',
      title: 'Severance',
      sort_title: 'severance',
      original_title: 'Severance',
      year: 2022,
      overview: 'Work-life balance taken literally.',
      status: 'continuing',
      runtime_minutes: 50,
      tmdb_id: 95396,
      imdb_id: 'tt11280740',
      tvdb_id: 371980,
      poster_url: null,
      backdrop_url: null,
      genres: ['Drama', 'Sci-Fi'],
      aliases: [],
      external_ids: [],
      seasons: [
        {
          id: 's1',
          season_number: 1,
          name: 'Season 1',
          air_date: '2022-02-18',
          episodes: [
            {
              id: 'ep1',
              season_number: 1,
              episode_number: 1,
              absolute_number: null,
              title: 'Good News About Hell',
              air_date: '2022-02-18',
              air_timestamp: '2022-02-18T05:00:00Z',
            },
            {
              id: 'ep2',
              season_number: 1,
              episode_number: 2,
              absolute_number: null,
              title: 'Half Loop',
              air_date: '2022-02-18',
              air_timestamp: '2022-02-18T05:00:00Z',
            },
          ],
        },
      ],
      created_at: '2025-01-01T00:00:00Z',
      updated_at: '2025-01-01T00:00:00Z',
    });

    const seriesTarget = {
      summary: {
        id: '200',
        media_item_id: '99',
        library_id: '2',
        root_folder_id: '2',
        label: 'Default',
        edition: null,
        folder_path: '/mnt/tv/Severance (2022)',
        quality_profile_id: '1',
        monitored: true,
        monitor_preset: 'all',
        minimum_availability: 'released',
        use_season_folders: true,
        source_kind: 'manual',
        file_count: 1,
        total_size_bytes: 4_500_000_000,
        owned_episodes: 1,
        monitored_episodes: 2,
        cutoff_met: false,
        tag_ids: [],
        routing_mode: 'auto',
      },
      files: [
        {
          id: '501',
          version_target_id: '200',
          relative_path: 'Season 01/Severance.S01E01.1080p.WEB-DL.DDP5.1.H.265-NTb.mkv',
          original_filename: null,
          size_bytes: 4_500_000_000,
          quality_tier: 'WEBDL-1080p',
          resolution: '1080p',
          quality_source: 'WEBDL',
          video_codec: 'HEVC',
          audio_codec: 'DDP',
          audio_channels: '5.1',
          hdr_format: 'Dolby Vision',
          release_group: 'NTb',
          edition: null,
          custom_format_score: 250,
          episode_ids: ['ep1'],
          discovered_at: '2025-01-02T00:00:00Z',
        },
      ],
      episodes: [
        { episode_id: 'ep1', monitored: true, has_file: true, cutoff_met: true },
        { episode_id: 'ep2', monitored: true, has_file: false, cutoff_met: false },
      ],
    };

    listTargetsMock.mockResolvedValueOnce({
      items: [seriesTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(seriesTarget);

    const { wrapper } = await mountDetail();

    // Season 1 starts collapsed by default, showing on-disk ratio on the header
    expect(wrapper.text()).toContain('1 / 2 on disk');
    expect(wrapper.text()).not.toContain('S01E01');
    const season1Toggle = wrapper
      .findAll('button[aria-expanded]')
      .find((b) => b.text().includes('Season 1'));
    expect(season1Toggle?.attributes('aria-expanded')).toBe('false');
    await season1Toggle!.trigger('click');
    await flushPromises();

    // Expanding Season 1 reveals S01E01 code, spec strip, and Missing state
    expect(wrapper.text()).toContain('S01E01');
    expect(wrapper.text()).toContain('Good News About Hell');
    expect(wrapper.text()).toContain('WEBDL-1080p');
    expect(wrapper.text()).toContain('Dolby Vision');
    expect(wrapper.text()).toContain('-NTb');
    expect(wrapper.text()).toContain('CF +250');
    expect(wrapper.text()).toContain('S01E02');
    expect(wrapper.text()).toContain('Half Loop');
    expect(wrapper.text()).toContain('Missing');
    // Matched episode files are shown inline, not duplicated in an Owned Files ledger above
    expect(wrapper.text()).not.toContain('OWNED FILES');

    // Filter to Missing hides S01E01
    const missingBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Missing');
    await missingBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).not.toContain('Good News About Hell');
    expect(wrapper.text()).toContain('Half Loop');

    // Monitor preset change calls applyMonitorPreset
    const presetSelect = wrapper.find('select[aria-label="Monitor preset"]');
    await presetSelect.setValue('future');
    await flushPromises();
    expect(applyMonitorPresetMock).toHaveBeenCalledWith('200', { preset: 'future' });

    wrapper.unmount();
  });

  it('auto search surfaces grabbed count, grab errors, and refreshes history when grabbed', async () => {
    automaticSearchMock.mockResolvedValueOnce({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 2,
      indexer_errors: ['NZBGeek: timeout'],
      grabbed: 1,
      delayed: 0,
      grab_errors: [],
      releases: [{ accepted: true }],
    });

    const { wrapper } = await mountDetail();
    const initialHistoryCalls = listHistoryMock.mock.calls.length;

    const autoBtn = wrapper.findAll('button').find((b) => b.text().includes('Auto Search'));
    expect(autoBtn).toBeDefined();
    await autoBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Grabbed 1.');
    expect(wrapper.text()).toContain('1 indexer warning(s): NZBGeek: timeout.');
    expect(listHistoryMock.mock.calls.length).toBeGreaterThan(initialHistoryCalls);

    // Grab error with 0 grabbed shows error banner
    automaticSearchMock.mockResolvedValueOnce({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      grabbed: 0,
      delayed: 0,
      grab_errors: ['Dune.2021.mkv: No enabled download client'],
      releases: [{ accepted: true }],
    });
    await autoBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Grab failed: Dune.2021.mkv: No enabled download client.');
    expect(wrapper.find('[role="status"]').classes()).toContain('text-err');
    wrapper.unmount();
  });

  it('disables hero Auto Search when active target has no quality profile', async () => {
    const noProfileTarget = {
      ...sampleTarget,
      summary: { ...sampleTarget.summary, quality_profile_id: null },
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [noProfileTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(noProfileTarget);

    const { wrapper } = await mountDetail();
    const autoBtn = wrapper.findAll('button').find((b) => b.text().includes('Auto Search'));
    expect(autoBtn?.attributes('disabled')).toBeDefined();
    expect(autoBtn?.attributes('title')).toContain('Assign a quality profile');
    wrapper.unmount();
  });

  it('interactive search preserves backend recommended order, allows retrying failed grabs, and explains zero indexers', async () => {
    interactiveSearchMock.mockResolvedValueOnce({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 2,
      indexer_errors: [],
      grabbed: 0,
      delayed: 0,
      grab_errors: [],
      releases: [
        {
          guid: 'shared-guid',
          indexer_id: '1',
          indexer_name: 'BTN',
          protocol: 'torrent',
          title: 'Dune.2021.2160p.REMUX-FirstByProfile',
          download_url_redacted: 'https://example.invalid/dl/1',
          quality: 'Remux-2160p',
          quality_rank: 0,
          custom_format_score: 100,
          matched_formats: [],
          accepted: true,
          rejection_reasons: [],
          flags: [],
          is_freeleech: false,
          is_blocklisted: false,
          is_season_pack: false,
          is_upgrade: false,
          matched_episode_ids: [],
          size_bytes: 50_000_000_000,
          seeders: 20,
          leechers: 2,
          peers: 22,
          age_hours: 10,
        },
        {
          guid: 'shared-guid',
          indexer_id: '2',
          indexer_name: 'PTP',
          protocol: 'torrent',
          title: 'Dune.2021.1080p.WEBDL-HigherCF',
          download_url_redacted: 'https://example.invalid/dl/2',
          quality: 'WEBDL-1080p',
          quality_rank: 2,
          custom_format_score: 5000,
          matched_formats: [],
          accepted: true,
          rejection_reasons: [],
          flags: [],
          is_freeleech: false,
          is_blocklisted: false,
          is_season_pack: false,
          is_upgrade: false,
          matched_episode_ids: [],
          size_bytes: 10_000_000_000,
          seeders: 50,
          leechers: 5,
          peers: 55,
          age_hours: 5,
        },
      ],
    });
    grabReleaseMock
      .mockRejectedValueOnce(new Error('Client offline'))
      .mockResolvedValueOnce({ outcome: 'grabbed' });

    const { wrapper } = await mountDetail();
    const interactiveBtn = wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Interactive');
    await interactiveBtn!.trigger('click');
    await flushPromises();

    // Default "Recommended" sort keeps backend order (2160p Remux first despite lower CF score)
    const rows = Array.from(document.body.querySelectorAll('tbody tr'));
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain('Dune.2021.2160p.REMUX-FirstByProfile');
    expect(rows[1].textContent).toContain('Dune.2021.1080p.WEBDL-HigherCF');

    // Failed grab exposes Retry button, and retrying succeeds
    const firstGrabBtn = Array.from(rows[0].querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Grab'),
    );
    expect(firstGrabBtn).toBeDefined();
    firstGrabBtn!.click();
    await flushPromises();

    expect(rows[0].textContent).toContain('Grab failed');
    const retryBtn = Array.from(rows[0].querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Retry'),
    );
    expect(retryBtn).toBeDefined();
    retryBtn!.click();
    await flushPromises();
    expect(rows[0].textContent).toContain('Grabbed');

    // Zero eligible indexers displays dedicated empty message
    interactiveSearchMock.mockResolvedValueOnce({
      version_target_id: '100',
      query_used: 'Dune 2021',
      has_quality_profile: true,
      indexers_queried: 0,
      indexer_errors: [],
      grabbed: 0,
      delayed: 0,
      grab_errors: [],
      releases: [],
    });
    const researchBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Re-search'),
    );
    researchBtn!.click();
    await flushPromises();
    expect(document.body.textContent).toContain('No eligible indexers were queried');

    wrapper.unmount();
  });

  it('disables Refresh Metadata with tooltip when media item has no linked TMDB ID', async () => {
    getMediaMock.mockResolvedValueOnce({
      ...sampleMovie,
      external_ids: [{ provider: 'imdb', external_id: 'tt1160419' }],
    });

    const { wrapper } = await mountDetail();
    const refreshBtn = wrapper.find('button[aria-label="Refresh Metadata"]');
    expect(refreshBtn.attributes('disabled')).toBeDefined();
    expect(refreshBtn.attributes('title')).toContain('No TMDB ID linked');
    wrapper.unmount();
  });

  it('Fix Match shows Current/In Library badges and supports direct tmdb:ID / IMDb ID lookup', async () => {
    lookupMediaMock
      .mockResolvedValueOnce([
        { tmdb_id: 438631, title: 'Dune', year: 2021, local_media_item_id: '42' },
        { tmdb_id: 693134, title: 'Dune: Part Two', year: 2024, local_media_item_id: '99' },
        { tmdb_id: 841, title: 'Dune', year: 1984, local_media_item_id: null },
      ])
      .mockResolvedValueOnce([
        { tmdb_id: 841, title: 'Dune', year: 1984, local_media_item_id: null },
      ])
      .mockResolvedValueOnce([
        { tmdb_id: 841, title: 'Dune', year: 1984, local_media_item_id: null },
      ]);

    const { wrapper } = await mountDetail();
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const fixBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Fix Match'));
    expect(fixBtn).toBeDefined();
    await fixBtn!.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain('Current');
    expect(dialog.textContent).toContain('In Library');
    const matchButtons = Array.from(dialog.querySelectorAll('button')).filter(
      (b) => b.textContent?.trim() === 'Match',
    );
    expect(matchButtons).toHaveLength(1);

    // Direct tmdb:841 lookup routes to tmdb_id param
    const searchInput = dialog.querySelector('input[type="search"]') as HTMLInputElement;
    const form = dialog.querySelector('form')!;
    searchInput.value = 'tmdb:841';
    searchInput.dispatchEvent(new Event('input'));
    form.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(lookupMediaMock).toHaveBeenLastCalledWith({ media_type: 'movie', tmdb_id: 841 });

    // Direct IMDb ID lookup routes to imdb_id param
    searchInput.value = 'tt0087182';
    searchInput.dispatchEvent(new Event('input'));
    form.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(lookupMediaMock).toHaveBeenLastCalledWith({ media_type: 'movie', imdb_id: 'tt0087182' });

    wrapper.unmount();
  });

  it('Fix Match allows merging into an existing In Library item and navigates to surviving ID', async () => {
    lookupMediaMock.mockResolvedValueOnce([
      { tmdb_id: 693134, title: 'Dune: Part Two', year: 2024, local_media_item_id: '99' },
    ]);
    rematchMediaItemMock.mockResolvedValueOnce({
      ...sampleMovie,
      id: '99',
      title: 'Dune: Part Two',
      year: 2024,
    });

    const { wrapper, router } = await mountDetail();
    const replaceSpy = vi.spyOn(router, 'replace');

    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const fixBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Fix Match'));
    expect(fixBtn).toBeDefined();
    await fixBtn!.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    const mergeBtn = Array.from(dialog.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Merge',
    ) as HTMLButtonElement | undefined;
    expect(mergeBtn).toBeDefined();
    mergeBtn!.click();
    await flushPromises();

    expect(dialog.textContent).toContain('Merge "Dune" into "Dune: Part Two"');
    expect(dialog.textContent).toContain('View Existing');

    const confirmBtn = Array.from(dialog.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Confirm Merge',
    ) as HTMLButtonElement | undefined;
    expect(confirmBtn).toBeDefined();
    confirmBtn!.click();
    await flushPromises();

    expect(rematchMediaItemMock).toHaveBeenCalledWith('42', {
      tmdb_id: 693134,
      merge_if_exists: true,
    });
    expect(replaceSpy).toHaveBeenCalledWith('/media/99');

    wrapper.unmount();
  });

  it('Organize drawer disables Apply Rename once queued and refreshes preview on media.organized SSE', async () => {
    const handlers: Array<(ev: Record<string, unknown>) => void> = [];
    const { useShellStore } = await import('@/stores/shell');
    const shell = useShellStore();
    vi.spyOn(shell, 'onEvent').mockImplementation(((name: string, fn: (ev: Record<string, unknown>) => void) => {
      if (name === 'media.updated') handlers.push(fn);
      return () => {};
    }) as never);

    previewOrganizeMock
      .mockResolvedValueOnce([
        {
          media_file_id: '500',
          current_relative_path: 'Dune.2021.mkv',
          proposed_relative_path: 'Dune (2021) [WEBDL-2160p].mkv',
          changed: true,
        },
      ])
      .mockResolvedValueOnce([
        {
          media_file_id: '500',
          current_relative_path: 'Dune (2021) [WEBDL-2160p].mkv',
          proposed_relative_path: 'Dune (2021) [WEBDL-2160p].mkv',
          changed: false,
        },
      ]);

    const { wrapper } = await mountDetail();
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const orgBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Organize / Rename'));
    expect(orgBtn).toBeDefined();
    await orgBtn!.trigger('click');
    await flushPromises();

    const applyBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Apply Rename'),
    ) as HTMLButtonElement | undefined;
    expect(applyBtn).toBeDefined();
    expect(applyBtn!.disabled).toBe(false);

    applyBtn!.click();
    await flushPromises();
    expect(applyOrganizeMock).not.toHaveBeenCalled();

    const confirmBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();
    expect(applyOrganizeMock).toHaveBeenCalledWith('100');
    expect(applyBtn!.disabled).toBe(true);
    expect(applyBtn!.textContent).toContain('Rename Queued');

    // Emit media.updated SSE with reason media.organized -> drawer refreshes preview to all compliant
    for (const h of handlers) {
      h({ media_item_id: '42', reason: 'media.organized' });
    }
    await flushPromises();

    expect(previewOrganizeMock).toHaveBeenCalledTimes(2);
    expect(document.body.textContent).toContain('Rename complete. Preview updated.');
    expect(document.body.textContent).toContain('already match the configured naming scheme');

    wrapper.unmount();
  });

  it('Edit Media drawer calls PATCH updateMediaItem by ID and VersionTargetStrip enforces permissions and multi-root Move', async () => {
    updateMediaItemMock.mockClear().mockResolvedValue({ ...sampleMovie, title: 'Dune Edited' });

    // Multi-root single library + 2 targets, user lacks library.delete and queue.manage
    const secondTarget = {
      ...sampleTarget,
      summary: { ...sampleTarget.summary, id: '101', label: '1080p', quality_profile_id: null },
      files: [],
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [sampleTarget.summary, secondTarget.summary],
      total: 2,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(sampleTarget).mockResolvedValueOnce(secondTarget);

    const { wrapper, shell } = await mountDetail(['library.view', 'library.manage']);
    shell.libraries = [
      {
        ...shell.libraries[0]!,
        root_folders: [
          { id: '1', library_id: '1', path: '/media/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' },
          { id: '2', library_id: '1', path: '/media/movies-4k', is_default: false, created_at: '2026-01-01T00:00:00Z' },
        ],
      },
    ];
    await flushPromises();

    // Target strip Auto Search button disabled because user lacks queue.manage
    const stripSearchBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Auto Search'));
    expect(stripSearchBtn).toBeDefined();
    expect(stripSearchBtn!.attributes('disabled')).toBeDefined();
    expect(stripSearchBtn?.attributes('title')).toContain('queue.manage');

    // Target strip overflow menu: Delete version hidden (no library.delete), Move Version… visible (2 root folders)
    await wrapper.find('button[aria-label="More version actions"]').trigger('click');
    expect(wrapper.find('button[aria-label="Delete version"]').exists()).toBe(false);
    const moveBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Move Version…'));
    expect(moveBtn).toBeDefined();

    // Edit Metadata drawer in Hero overflow calls updateMediaItem('42', ...) instead of upsertMovie
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const editBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Edit Metadata'));
    expect(editBtn).toBeDefined();
    await editBtn!.trigger('click');
    await flushPromises();

    const saveBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Save Changes'),
    ) as HTMLButtonElement | undefined;
    expect(saveBtn).toBeDefined();
    saveBtn!.click();
    await flushPromises();

    expect(updateMediaItemMock).toHaveBeenCalledWith(
      '42',
      expect.objectContaining({ title: 'Dune', year: 2021 }),
    );

    wrapper.unmount();
  });

  it('TV detail allows assigning unmatched files, gates season/episode Auto Search on queue.manage, and keeps DB monitoring enabled in Read-Only Safe Mode', async () => {
    assignFileEpisodesMock.mockClear().mockResolvedValue(undefined);
    const sampleSeries = {
      ...sampleMovie,
      media_type: 'series' as const,
      title: 'Andor',
      seasons: [
        {
          id: '10',
          season_number: 1,
          name: 'Season 1',
          overview: null,
          poster_url: null,
          air_date: '2022-09-21',
          episodes: [
            {
              id: '101',
              season_number: 1,
              episode_number: 1,
              absolute_number: null,
              title: 'Kassa',
              overview: null,
              air_date: '2022-09-21',
              air_timestamp: null,
              runtime_mins: 42,
            },
          ],
        },
      ],
    };
    const tvTarget = {
      ...sampleTarget,
      files: [
        {
          ...sampleTarget.files[0]!,
          id: '701',
          relative_path: 'Season 01/Unknown.Special.mkv',
          episode_ids: [],
        },
      ],
      episodes: [
        {
          episode_id: '101',
          season_number: 1,
          episode_number: 1,
          monitored: true,
          has_file: false,
          cutoff_met: false,
        },
      ],
    };
    getMediaMock.mockResolvedValueOnce(sampleSeries);
    listTargetsMock.mockResolvedValueOnce({
      items: [tvTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(tvTarget);

    // User lacks queue.manage, Read-Only Safe Mode enabled
    const { wrapper } = await mountDetail(['library.view', 'library.manage', 'library.delete']);
    const auth = useAuthStore();
    auth.readOnlyMode = true;
    await flushPromises();

    // Expand Season 1 to inspect episode controls
    const season1Toggle = wrapper
      .findAll('button[aria-expanded]')
      .find((b) => b.text().includes('Season 1'));
    await season1Toggle!.trigger('click');
    await flushPromises();

    // Season & episode Auto Search buttons disabled due to missing queue.manage
    const seasonAutoBtn = wrapper.find('button[aria-label="Auto search Season 1"]');
    const epAutoBtn = wrapper.find('button[aria-label="Auto search S01E01"]');
    expect(seasonAutoBtn.attributes('disabled')).toBeDefined();
    expect(seasonAutoBtn.attributes('title')).toContain('queue.manage');
    expect(epAutoBtn.attributes('disabled')).toBeDefined();
    expect(epAutoBtn.attributes('title')).toContain('queue.manage');

    // Monitor preset & episode monitor remain enabled in Read-Only Safe Mode (DB-only)
    expect(wrapper.find('select[aria-label="Monitor preset"]').attributes('disabled')).toBeUndefined();
    expect(wrapper.find('button[aria-label="Unmonitor S01E01"]').attributes('disabled')).toBeUndefined();

    // Unmatched file in OwnedFilesLedger has Assign button that opens Match File to Episode modal
    const assignBtn = wrapper.find('button[aria-label="Assign file to episode"]');
    expect(assignBtn.exists()).toBe(true);
    await assignBtn.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    const checkboxes = Array.from(
      dialog!.querySelectorAll('input[type="checkbox"]'),
    ) as HTMLInputElement[];
    expect(checkboxes.length).toBeGreaterThan(0);
    checkboxes[0].checked = true;
    checkboxes[0].dispatchEvent(new Event('change'));
    await flushPromises();

    const saveMatchBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Save Match'),
    ) as HTMLButtonElement | undefined;
    expect(saveMatchBtn).toBeDefined();
    saveMatchBtn!.click();
    await flushPromises();

    expect(assignFileEpisodesMock).toHaveBeenCalledWith('701', { episode_ids: ['101'] });

    wrapper.unmount();
  });

  it('MDR-003/009/010/016: Fix Match numeric title searches by term, Read-Only allows DB-only delete, queue.view gates history, and collection_name renders', async () => {
    getMediaMock.mockResolvedValueOnce({
      ...sampleMovie,
      collection_id: '9',
      collection_name: 'Dune Collection',
    });
    listHistoryMock.mockClear();

    const { wrapper } = await mountDetail(['library.view', 'library.manage', 'library.delete']);
    const auth = useAuthStore();
    auth.readOnlyMode = true;
    await flushPromises();

    // MDR-016: collection_name shown in Hero pill
    expect(wrapper.text()).toContain('Dune Collection');
    // MDR-010: without queue.view, Activity History is hidden and listHistory is not called
    expect(wrapper.text()).not.toContain('ACTIVITY HISTORY');
    expect(listHistoryMock).not.toHaveBeenCalled();

    // MDR-009: Hero Delete remains clickable in Read-Only mode for DB-only deletion
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const heroDeleteBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Delete Title'));
    expect(heroDeleteBtn).toBeDefined();
    expect(heroDeleteBtn!.attributes('disabled')).toBeUndefined();
    await heroDeleteBtn!.trigger('click');
    await flushPromises();
    const deleteDialog = document.body.querySelector('[role="dialog"]');
    const deleteFilesCheckbox = deleteDialog?.querySelector('input[type="checkbox"]') as HTMLInputElement | null;
    expect(deleteFilesCheckbox?.disabled).toBe(true);

    const cancelDelete = Array.from(deleteDialog!.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Cancel'),
    ) as HTMLButtonElement | undefined;
    cancelDelete?.click();
    await flushPromises();

    // MDR-003: numeric title "1917" searches by term, explicit "tmdb:530915" searches by tmdb_id
    lookupMediaMock.mockClear().mockResolvedValue([]);
    await wrapper.find('button[aria-label="Title actions"]').trigger('click');
    const fixMatchBtn = wrapper.findAll('button[role="menuitem"]').find((b) => b.text().includes('Fix Match'));
    await fixMatchBtn!.trigger('click');
    await flushPromises();

    const searchInput = document.body.querySelector('input[type="search"]') as HTMLInputElement;
    searchInput.value = '1917';
    searchInput.dispatchEvent(new Event('input'));
    const form = searchInput.closest('form')!;
    form.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(lookupMediaMock).toHaveBeenLastCalledWith({ media_type: 'movie', term: '1917' });

    searchInput.value = 'tmdb:530915';
    searchInput.dispatchEvent(new Event('input'));
    form.dispatchEvent(new Event('submit'));
    await flushPromises();
    expect(lookupMediaMock).toHaveBeenLastCalledWith({ media_type: 'movie', tmdb_id: 530915 });

    wrapper.unmount();
  });

  it('MDR-002/011/017 & Spec Gaps #1/#4/#5: TV missing_monitored_count, scene badge, live delayed grab, custom query & episode override fallback', async () => {
    const tvMedia = {
      ...sampleMovie,
      id: '77',
      media_type: 'series',
      title: 'Andor',
      seasons: [
        {
          id: '10',
          season_number: 1,
          name: 'Season 1',
          episodes: [
            {
              id: '501',
              season_number: 1,
              episode_number: 1,
              scene_season_number: 2,
              scene_episode_number: 1,
              title: 'Kassa',
              air_date: '2022-09-21',
            },
            {
              id: '502',
              season_number: 1,
              episode_number: 2,
              title: 'That Would Be Me',
              air_date: '2022-09-21',
            },
          ],
        },
      ],
    };
    const tvTarget = {
      ...sampleTarget,
      summary: {
        ...sampleTarget.summary,
        id: '300',
        media_item_id: '77',
        label: '1080p',
        monitored: true,
        cutoff_met: false,
        file_count: 1,
        missing_monitored_count: 1,
        best_resolution: '1080p',
        best_hdr: null,
      },
      files: [
        {
          ...sampleTarget.files[0],
          id: '901',
          episode_ids: ['501'],
          release_group: 'NTb',
        },
      ],
      episodes: [
        { episode_id: '501', monitored: true, has_file: true, cutoff_met: true },
        { episode_id: '502', monitored: true, has_file: false, cutoff_met: false },
      ],
    };

    getMediaMock.mockResolvedValueOnce(tvMedia);
    listTargetsMock.mockResolvedValueOnce({
      items: [tvTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(tvTarget);
    listDelayedGrabsMock.mockResolvedValueOnce({
      items: [
        {
          id: 'dg-1',
          media_item_id: '77',
          version_target_id: '300',
          episode_ids: ['502'],
          release_title: 'Andor.S01E02.1080p.WEB-DL-NTb',
          protocol: 'torrent',
          state: 'pending',
          grab_after_at: '2026-01-01T12:00:00Z',
          created_at: '2026-01-01T11:00:00Z',
          published_at: '2026-01-01T10:00:00Z',
          reason: 'Delay profile',
        },
      ],
      total: 1,
      page: 1,
      page_size: 50,
      has_more: false,
    });

    const { wrapper } = await mountDetail(undefined, '77');

    // MDR-011: Missing (1) takes precedence over Upgrade Wanted
    expect(wrapper.text()).toContain('Missing (1)');
    // Expand Season 1 to inspect episode rows
    const season1Toggle = wrapper
      .findAll('button[aria-expanded]')
      .find((b) => b.text().includes('Season 1'));
    await season1Toggle!.trigger('click');
    await flushPromises();
    // Spec Gap #4: Scene numbering badge shown when scene_season_number differs
    expect(wrapper.text()).toContain('Scene S02E01');
    // Spec Gap #1: Delayed grab strip shown + Grab Now invokes grabDelayedNow
    expect(wrapper.text()).toContain('Andor.S01E02.1080p.WEB-DL-NTb');
    const grabNowBtn = wrapper.findAll('button').find((b) => b.text().includes('Grab Now'));
    expect(grabNowBtn).toBeDefined();
    await grabNowBtn!.trigger('click');
    await flushPromises();
    expect(grabDelayedNowMock).toHaveBeenCalledWith('dg-1');

    // MDR-002 + Spec Gap #5: Episode interactive search passes scope episode fallback on Override & supports query_override + indexer_telemetry
    interactiveSearchMock.mockResolvedValueOnce({
      version_target_id: '300',
      query_used: 'Andor S01E02',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [{ indexer_id: 'ix-1', indexer_name: 'BTN', status: 'ok', result_count: 1, latency_ms: 42, error: null }],
      releases: [
        {
          indexer_id: 'ix-1',
          indexer_name: 'BTN',
          title: 'Andor.S01E02.720p.WEB-DL-NTb',
          protocol: 'torrent',
          download_url: 'https://example.invalid/andor.torrent',
          size_bytes: 1_000_000_000,
          accepted: false,
          rejection_reasons: ['Below cutoff'],
          matched_episode_ids: [],
          custom_format_score: 0,
        },
      ],
    });
    grabReleaseMock.mockClear().mockResolvedValueOnce({ outcome: 'grabbed' });

    const epInteractiveBtn = wrapper.find('button[aria-label="Interactive search S01E02"]');
    await epInteractiveBtn.trigger('click');
    await flushPromises();

    expect(document.body.textContent).toContain('BTN');
    expect(document.body.textContent).toContain('42ms');

    const overrideBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Override'),
    ) as HTMLButtonElement | undefined;
    expect(overrideBtn).toBeDefined();
    overrideBtn!.click();
    await flushPromises();

    // Rejected release override requires explicit confirmation before grabbing
    expect(grabReleaseMock).not.toHaveBeenCalled();
    const confirmOverrideBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Confirm Override'),
    ) as HTMLButtonElement | undefined;
    expect(confirmOverrideBtn).toBeDefined();
    confirmOverrideBtn!.click();
    await flushPromises();

    expect(grabReleaseMock).toHaveBeenCalledWith(
      expect.objectContaining({
        version_target_id: '300',
        episode_ids: ['502'],
      }),
    );

    wrapper.unmount();
  });

  it('displays target preferred_language chip and creates a strict French + edition version target', async () => {
    const frenchTarget = {
      ...sampleTarget,
      summary: {
        ...sampleTarget.summary,
        preferred_language: 'French',
        edition: "Director's Cut",
      },
    };
    listTargetsMock.mockResolvedValueOnce({
      items: [frenchTarget.summary],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    getTargetMock.mockResolvedValueOnce(frenchTarget);

    const { wrapper } = await mountDetail();
    expect(wrapper.text()).toContain('Language: French');
    expect(wrapper.text()).toContain("Edition: Director's Cut");

    const targetsApi = await import('@/api/targets');
    vi.mocked(targetsApi.createTarget).mockClear().mockResolvedValueOnce({
      ...sampleTarget,
      summary: { ...sampleTarget.summary, id: '101', label: "Director's Cut (French)", preferred_language: 'French', edition: "Director's Cut" },
    } as never);

    const addVersionBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Version'));
    expect(addVersionBtn).toBeDefined();
    await addVersionBtn!.trigger('click');
    await flushPromises();

    // Select French in Target Audio Language dropdown
    const selects = Array.from(document.body.querySelectorAll('form#version-target-form select')) as HTMLSelectElement[];
    const langSelect = selects.find((sel) =>
      Array.from(sel.options).some((opt) => opt.value === 'French'),
    );
    expect(langSelect).toBeDefined();
    langSelect!.value = 'French';
    langSelect!.dispatchEvent(new Event('change'));
    await flushPromises();

    // Click Director's Cut edition preset chip
    const dcPresetBtn = Array.from(document.body.querySelectorAll('form#version-target-form button')).find(
      (b) => b.textContent?.trim() === "Director's Cut",
    ) as HTMLButtonElement | undefined;
    expect(dcPresetBtn).toBeDefined();
    dcPresetBtn!.click();
    await flushPromises();

    expect(document.body.textContent).toContain('Strict targeting');
    expect(document.body.textContent).toContain('French audio');

    const form = document.body.querySelector('form#version-target-form') as HTMLFormElement;
    form.dispatchEvent(new Event('submit', { cancelable: true }));
    await flushPromises();

    expect(targetsApi.createTarget).toHaveBeenCalledWith(
      '42',
      expect.objectContaining({
        label: "Director's Cut (French)",
        edition: "Director's Cut",
        preferred_language: 'French',
      }),
    );

    wrapper.unmount();
  });

  it('TargetQueueStrip collapses 3+ active downloads into a summary bar and expands into a bounded list', async () => {
    const { default: TargetQueueStrip } = await import(
      '@/components/media/target/TargetQueueStrip.vue'
    );
    const makeEntry = (i: number, pct: number) => ({
      item: {
        client_id: '1',
        external_id: `ext-${i}`,
        title: `Vampirina.S01E0${i}.1080p.WEB-DL`,
        progress_pct: pct,
        is_stalled: false,
      },
      tracked_download: null,
    });

    const wrapper = mount(TargetQueueStrip, {
      props: {
        queueEntries: [makeEntry(1, 100), makeEntry(2, 50), makeEntry(3, 0)] as never,
        delayedGrabs: [],
        canGrab: true,
      },
      global: {
        stubs: { RouterLink: { template: '<a><slot /></a>' } },
      },
    });

    // Collapsed by default so a big batch of episode downloads doesn't create a wall
    expect(wrapper.text()).toContain('3 Active Downloads');
    expect(wrapper.text()).toContain('50% avg');
    expect(wrapper.text()).not.toContain('Vampirina.S01E01.1080p.WEB-DL');

    // Expand to reveal bounded scrollable list
    const showBtn = wrapper.findAll('button').find((b) => b.text().includes('Show'));
    expect(showBtn).toBeDefined();
    await showBtn!.trigger('click');

    expect(wrapper.text()).toContain('Vampirina.S01E01.1080p.WEB-DL');
    expect(wrapper.text()).toContain('Vampirina.S01E03.1080p.WEB-DL');
    expect(wrapper.html()).toContain('max-h-64');
  });

  it('MediaActivityHistory defaults to collapsed accordion and paginates Previous / Next', async () => {
    const { default: MediaActivityHistory } = await import(
      '@/components/media/detail/MediaActivityHistory.vue'
    );
    const wrapper = mount(MediaActivityHistory, {
      props: {
        items: [
          {
            id: '1',
            event_type: 'grabbed',
            source_title: 'Vampirina.S01E01.1080p.WEB-DL',
            quality: 'WEBDL-1080p',
            indexer_name: 'BTN',
            created_at: '2026-12-20T05:00:00Z',
          } as never,
        ],
        total: 25,
        page: 1,
        pageSize: 10,
        hasMore: true,
        loadingMore: false,
      },
    });

    // Defaulted to closed
    expect(wrapper.text()).toContain('ACTIVITY HISTORY');
    expect(wrapper.text()).toContain('25');
    expect(wrapper.text()).not.toContain('Vampirina.S01E01.1080p.WEB-DL');

    // Expand accordion
    await wrapper.find('button').trigger('click');
    expect(wrapper.text()).toContain('Vampirina.S01E01.1080p.WEB-DL');
    expect(wrapper.text()).toContain('Page 1 / 3');

    const nextBtn = wrapper.findAll('button').find((b) => b.text().includes('Next'));
    expect(nextBtn).toBeDefined();
    await nextBtn!.trigger('click');
    expect(wrapper.emitted('changePage')?.[0]).toEqual([2]);
  });

  it('shows persistent Move now banner when getTarget returns a routing_suggestion', async () => {
    getTargetMock.mockResolvedValueOnce({
      ...sampleTarget,
      routing_suggestion: {
        matched_rule_id: '9',
        matched_rule_name: 'Kid TV Shows',
        dest_library_id: '3',
        dest_library_name: 'Kid TV Shows',
        dest_root_folder_id: '30',
        dest_root_folder_path: '/data/media/kids-tv',
        suggested_label: null,
        suggested_folder_path: null,
        collision_level: 'none',
        auto_move_job_id: null,
      },
    } as never);

    const { wrapper } = await mountDetail();
    expect(wrapper.text()).toContain('Matches routing rule');
    expect(wrapper.text()).toContain('Kid TV Shows');
    expect(wrapper.text()).toContain('Move now');

    const dismissBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Dismiss');
    expect(dismissBtn).toBeDefined();
    await dismissBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).not.toContain('Matches routing rule');

    wrapper.unmount();
  });
});

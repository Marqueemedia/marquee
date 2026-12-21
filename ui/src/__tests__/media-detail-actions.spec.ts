/**
 * MediaDetailView specs covering Fix Match, Edit Media, VersionTargetStrip,
 * preferred_language targets, TargetQueueStrip, MediaActivityHistory, and routing banners.
 */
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


describe('MediaDetailView — Actions, Fix Match & Queue/History', () => {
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

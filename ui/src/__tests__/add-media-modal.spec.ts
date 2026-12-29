import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import { useAuthStore } from '@/stores/auth';
import { ApiClientError } from '@/lib/api';

const listLibrariesMock = vi.fn();
const listQualityProfilesMock = vi.fn();
const listTagsMock = vi.fn();
const getVersionsSettingsMock = vi.fn();
const evaluateRoutingMock = vi.fn();
const listTargetsMock = vi.fn();
const createTargetMock = vi.fn();
const upsertMovieMock = vi.fn();
const upsertSeriesMock = vi.fn();
const refreshMediaMetadataMock = vi.fn();
const getAutomationSettingsMock = vi.fn();

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => listLibrariesMock(...args),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: (...args: unknown[]) => listQualityProfilesMock(...args),
}));

vi.mock('@/api/tags', () => ({
  listTags: (...args: unknown[]) => listTagsMock(...args),
}));

vi.mock('@/api/routing', () => ({
  getVersionsSettings: (...args: unknown[]) => getVersionsSettingsMock(...args),
  evaluateRouting: (...args: unknown[]) => evaluateRoutingMock(...args),
}));

vi.mock('@/api/targets', () => ({
  listTargets: (...args: unknown[]) => listTargetsMock(...args),
  createTarget: (...args: unknown[]) => createTargetMock(...args),
}));

vi.mock('@/api/media', () => ({
  lookupMedia: vi.fn().mockResolvedValue([]),
  upsertMovie: (...args: unknown[]) => upsertMovieMock(...args),
  upsertSeries: (...args: unknown[]) => upsertSeriesMock(...args),
  refreshMediaMetadata: (...args: unknown[]) => refreshMediaMetadataMock(...args),
}));

vi.mock('@/api/settings', () => ({
  getAutomationSettings: (...args: unknown[]) => getAutomationSettingsMock(...args),
}));

function seedAdmin(): void {
  const auth = useAuthStore();
  auth.adoptPrincipal({
    user_id: '00000000-0000-0000-0000-000000000001',
    username: 'admin',
    email: null,
    roles: ['Admin'],
    permissions: ['library.view', 'library.manage', 'queue.manage', 'system.settings'],
    read_only_mode: false,
  });
}

describe('AddMediaModal multi-version builder', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    localStorage.clear();
    vi.clearAllMocks();

    listLibrariesMock.mockResolvedValue([
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        default_quality_profile_id: '1',
        root_folders: [{ id: '10', library_id: '1', path: '/mnt/movies', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
        default_use_season_folders: false,
        default_tags: [],
      },
    ]);
    listQualityProfilesMock.mockResolvedValue([
      { id: '1', name: '1080p HD', media_type: 'movie', mode: 'simple' },
      { id: '2', name: '4K Remux', media_type: 'movie', mode: 'advanced' },
      { id: '3', name: 'TV 1080p', media_type: 'series', mode: 'simple' },
      { id: '4', name: 'TV 4K', media_type: 'series', mode: 'simple' },
    ]);
    listTagsMock.mockResolvedValue([
      { id: '5', name: '4k' },
      { id: '6', name: 'kids' },
    ]);
    getVersionsSettingsMock.mockResolvedValue({
      folder_layout: 'shared_folder',
      default_label_from_library: true,
    });
    evaluateRoutingMock.mockResolvedValue({
      evaluation: { matched_rule_id: null, matched_rule_name: null },
      folder_layout: 'shared_folder',
    });
    listTargetsMock.mockResolvedValue({ items: [], total: 0, page: 1, page_size: 100, has_more: false });
    upsertMovieMock.mockResolvedValue({ id: '99' });
    upsertSeriesMock.mockResolvedValue({ id: '101' });
    refreshMediaMetadataMock.mockResolvedValue({ id: '99' });
    getAutomationSettingsMock.mockResolvedValue({ auto_search_on_add: true });
    createTargetMock.mockImplementation(async (_id: string, body: Record<string, unknown>) => ({
      summary: {
        id: String(Math.floor(Math.random() * 10_000)),
        library_id: body.library_id,
        root_folder_id: body.root_folder_id,
        label: body.label,
        folder_path: body.folder_path,
      },
    }));
  });

  it('adds multiple versions to the same library with auto-picked alternate profile, unique labels, and same-folder warning', async () => {
    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Dune',
          year: 2021,
          tmdb_id: 438631,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'Desert planet.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      expect(dialog.querySelectorAll('[data-testid="version-draft-card"]').length).toBe(1);

      const addVersionBtn = dialog.querySelector('[data-testid="add-version-btn"]') as HTMLButtonElement;
      addVersionBtn.click();
      await flushPromises();

      const cards = dialog.querySelectorAll('[data-testid="version-draft-card"]');
      expect(cards.length).toBe(2);

      const labelInputs = dialog.querySelectorAll('[data-testid="version-label-input"]') as NodeListOf<HTMLInputElement>;
      expect(labelInputs[0]!.value).toBe('1080p HD');
      expect(labelInputs[1]!.value).toBe('4K Remux');

      // Same-folder warning should appear when two versions target the same folder
      expect(dialog.querySelector('[data-testid="same-folder-warning"]')).not.toBeNull();

      const submitBtn = dialog.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement;
      expect(submitBtn.textContent).toContain('Add 2 Versions');
      submitBtn.click();
      await flushPromises();

      expect(upsertMovieMock).toHaveBeenCalledTimes(1);
      expect(createTargetMock).toHaveBeenCalledTimes(2);
      expect(createTargetMock).toHaveBeenNthCalledWith(
        1,
        '99',
        expect.objectContaining({
          library_id: '1',
          root_folder_id: '10',
          label: '1080p HD',
          quality_profile_id: '1',
          folder_path: 'Dune (2021)',
          monitored: true,
          search_on_add: true,
        }),
      );
      expect(createTargetMock).toHaveBeenNthCalledWith(
        2,
        '99',
        expect.objectContaining({
          library_id: '1',
          root_folder_id: '10',
          label: '4K Remux',
          quality_profile_id: '2',
          folder_path: 'Dune (2021)',
          monitored: true,
          search_on_add: true,
        }),
      );
    } finally {
      wrapper.unmount();
    }
  });

  it('supports edition presets, preferred audio language, separate folder suggestions, and per-version tags', async () => {
    getVersionsSettingsMock.mockResolvedValueOnce({
      folder_layout: 'separate_folders',
      default_label_from_library: true,
    });

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Blade Runner',
          year: 1982,
          tmdb_id: 78,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'Replicants.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      (dialog.querySelector('[data-testid="add-version-btn"]') as HTMLButtonElement).click();
      await flushPromises();

      const cards = dialog.querySelectorAll('[data-testid="version-draft-card"]');
      const secondCard = cards[1]!;

      // Click "Director's Cut" preset on second version
      const dcBtn = Array.from(secondCard.querySelectorAll('button')).find(
        (b) => b.textContent?.trim() === "Director's Cut",
      ) as HTMLButtonElement;
      dcBtn.click();
      await flushPromises();

      // Choose French audio language on second version
      const langSelect = secondCard.querySelector('[data-testid="version-language-select"]') as HTMLSelectElement;
      langSelect.value = 'French';
      langSelect.dispatchEvent(new Event('change'));
      await flushPromises();

      const labelInput = secondCard.querySelector('[data-testid="version-label-input"]') as HTMLInputElement;
      expect(labelInput.value).toBe("Director's Cut (French)");
      expect(secondCard.textContent).toContain('French audio');
      expect(secondCard.textContent).toContain("Director's Cut");

      // Expand More options and select #4k tag
      const moreBtn = secondCard.querySelector('[data-testid="version-more-options-btn"]') as HTMLButtonElement;
      moreBtn.click();
      await flushPromises();

      const folderInput = secondCard.querySelector('[data-testid="version-folder-path-input"]') as HTMLInputElement;
      expect(folderInput.value).toBe("Blade Runner (1982) {edition-Director's Cut}");

      const tagBtn = Array.from(secondCard.querySelectorAll('button')).find(
        (b) => b.textContent?.trim() === '#4k',
      ) as HTMLButtonElement;
      tagBtn.click();
      await flushPromises();

      // Separate folder paths mean no same-folder warning
      expect(dialog.querySelector('[data-testid="same-folder-warning"]')).toBeNull();

      (dialog.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement).click();
      await flushPromises();

      expect(createTargetMock).toHaveBeenNthCalledWith(
        2,
        '99',
        expect.objectContaining({
          label: "Director's Cut (French)",
          edition: "Director's Cut",
          preferred_language: 'French',
          folder_path: "Blade Runner (1982) {edition-Director's Cut}",
          tag_ids: ['5'],
        }),
      );
    } finally {
      wrapper.unmount();
    }
  });

  it('blocks duplicate version labels in the same library and lets existing titles add a new version to the same library', async () => {
    listTargetsMock.mockResolvedValueOnce({
      items: [
        {
          id: '500',
          library_id: '1',
          root_folder_id: '10',
          label: 'Default',
          quality_profile_id: '1',
          folder_path: 'Arrival (2016)',
        },
      ],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Arrival',
          year: 2016,
          tmdb_id: 329865,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'First contact.',
          local_media_item_id: '42',
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      expect(dialog.textContent).toContain('Already in: Movies');

      // Initial draft automatically avoids colliding with existing "Default" / profile 1
      const labelInput = dialog.querySelector('[data-testid="version-label-input"]') as HTMLInputElement;
      expect(labelInput.value).toBe('4K Remux');

      // Setting the label to collide with existing "Default" disables submit with inline alert
      labelInput.value = 'Default';
      labelInput.dispatchEvent(new Event('input'));
      await flushPromises();

      const submitBtn = dialog.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement;
      expect(submitBtn.disabled).toBe(true);
      expect(dialog.textContent).toContain('already exists in Movies');

      // Fixing the label enables submit and creates the new version on existing item 42
      labelInput.value = 'IMAX';
      labelInput.dispatchEvent(new Event('input'));
      await flushPromises();

      expect(submitBtn.disabled).toBe(false);
      submitBtn.click();
      await flushPromises();

      expect(upsertMovieMock).not.toHaveBeenCalled();
      expect(createTargetMock).toHaveBeenCalledWith(
        '42',
        expect.objectContaining({
          library_id: '1',
          label: 'IMAX',
        }),
      );
    } finally {
      wrapper.unmount();
    }
  });

  it('supports per-version monitor presets and monitored state for TV series, and safely retries partial failures', async () => {
    listLibrariesMock.mockResolvedValueOnce([
      {
        id: '2',
        name: 'TV Shows',
        media_type: 'series',
        enabled: true,
        default_quality_profile_id: '3',
        root_folders: [{ id: '20', library_id: '2', path: '/mnt/tv', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
        default_use_season_folders: true,
        default_tags: [],
      },
    ]);

    createTargetMock
      .mockResolvedValueOnce({
        summary: {
          id: '701',
          library_id: '2',
          root_folder_id: '20',
          label: 'TV 1080p',
          folder_path: 'Andor (2022)',
        },
      })
      .mockRejectedValueOnce(new ApiClientError(503, 'Temporary DB lock', 'unavailable'))
      .mockResolvedValueOnce({
        summary: {
          id: '702',
          library_id: '2',
          root_folder_id: '20',
          label: 'TV 4K',
          folder_path: 'Andor (2022)',
        },
      });

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'series',
        initialSelection: {
          media_type: 'series',
          title: 'Andor',
          year: 2022,
          tmdb_id: 83867,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'Rebellion.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      (dialog.querySelector('[data-testid="add-version-btn"]') as HTMLButtonElement).click();
      await flushPromises();

      const cards = dialog.querySelectorAll('[data-testid="version-draft-card"]');
      const secondCard = cards[1]!;

      // Set second version monitor preset to "latest_season" and uncheck monitored
      const presetSelect = secondCard.querySelector('[data-testid="version-monitor-preset-select"]') as HTMLSelectElement;
      presetSelect.value = 'latest_season';
      presetSelect.dispatchEvent(new Event('change'));
      const secondMonitored = secondCard.querySelector('input[type="checkbox"]') as HTMLInputElement;
      secondMonitored.click();
      await flushPromises();

      // First submit: version 1 succeeds, version 2 fails
      const submitBtn = dialog.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement;
      submitBtn.click();
      await flushPromises();

      expect(createTargetMock).toHaveBeenCalledTimes(2);
      expect(dialog.textContent).toContain('Temporary DB lock');
      expect(cards[0]!.textContent).toContain('Added');

      // Retry submit: only version 2 is sent (version 1 is skipped)
      submitBtn.click();
      await flushPromises();

      expect(createTargetMock).toHaveBeenCalledTimes(3);
      expect(createTargetMock).toHaveBeenNthCalledWith(
        3,
        '101',
        expect.objectContaining({
          library_id: '2',
          label: 'TV 4K',
          monitored: false,
          monitor_preset: 'latest_season',
          search_on_add: false,
        }),
      );
      expect(wrapper.emitted('added')).toEqual([['101']]);
    } finally {
      wrapper.unmount();
    }
  });

  it('pre-selects the default library for the media type instead of the alphabetically first library', async () => {
    listLibrariesMock.mockResolvedValueOnce([
      {
        id: '10',
        name: '4K Movies',
        media_type: 'movie',
        enabled: true,
        is_default: false,
        default_quality_profile_id: '2',
        root_folders: [{ id: '100', library_id: '10', path: '/mnt/movies-4k', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
        default_use_season_folders: false,
        default_tags: [],
      },
      {
        id: '20',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        is_default: true,
        default_quality_profile_id: '1',
        root_folders: [{ id: '200', library_id: '20', path: '/mnt/movies', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
        default_use_season_folders: false,
        default_tags: [],
      },
    ]);

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Arrival',
          year: 2016,
          tmdb_id: 329865,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'First contact.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      const libSelect = dialog.querySelector('select[id^="add-lib-"]') as HTMLSelectElement;
      expect(libSelect.value).toBe('20');

      // User can still switch manually to 4K Movies
      libSelect.value = '10';
      libSelect.dispatchEvent(new Event('change'));
      await flushPromises();
      expect(libSelect.value).toBe('10');
    } finally {
      wrapper.unmount();
    }
  });

  it('submits series_type, episode_ordering, and monitor_new_items when adding a series', async () => {
    listLibrariesMock.mockResolvedValueOnce([
      {
        id: '30',
        name: 'TV Shows',
        media_type: 'series',
        enabled: true,
        is_default: true,
        default_quality_profile_id: '3',
        root_folders: [{ id: '300', library_id: '30', path: '/mnt/tv', is_default: true }],
        default_monitor_preset: 'first_season',
        default_minimum_availability: 'released',
        default_use_season_folders: true,
        default_tags: [],
      },
    ]);
    upsertSeriesMock.mockResolvedValueOnce({ id: '777' });
    refreshMediaMetadataMock.mockResolvedValueOnce({});
    createTargetMock.mockResolvedValueOnce({ summary: { id: '888' } });

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'series',
        initialSelection: {
          media_type: 'series',
          title: 'Daily Show',
          year: 2024,
          tmdb_id: 99999,
          tvdb_id: 88888,
          imdb_id: null,
          poster_url: null,
          overview: 'Nightly news satire.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      const seriesTypeSel = dialog.querySelector('[data-testid="add-media-series-type"]') as HTMLSelectElement;
      const orderingSel = dialog.querySelector('[data-testid="add-media-episode-ordering"]') as HTMLSelectElement;
      const monNewSel = dialog.querySelector('[data-testid="version-monitor-new-items-select"]') as HTMLSelectElement;

      seriesTypeSel.value = 'daily';
      seriesTypeSel.dispatchEvent(new Event('change'));
      orderingSel.value = 'tvdb_aired';
      orderingSel.dispatchEvent(new Event('change'));
      monNewSel.value = 'none';
      monNewSel.dispatchEvent(new Event('change'));
      await flushPromises();

      const submitBtn = dialog.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement;
      submitBtn.click();
      await flushPromises();

      expect(upsertSeriesMock).toHaveBeenCalledWith(
        expect.objectContaining({
          series_type: 'daily',
          episode_ordering: 'tvdb_aired',
        }),
      );
      expect(createTargetMock).toHaveBeenCalledWith(
        '777',
        expect.objectContaining({
          monitor_preset: 'first_season',
          monitor_new_items: 'none',
        }),
      );
    } finally {
      wrapper.unmount();
    }
  });
});

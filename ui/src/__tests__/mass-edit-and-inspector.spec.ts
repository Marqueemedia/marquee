import { describe, expect, it, vi, beforeEach } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createRouter, createMemoryHistory } from 'vue-router';
import { i18n } from '@/i18n';
import LibraryView from '@/views/library/LibraryView.vue';
import AddMediaModal from '@/components/media/AddMediaModal.vue';
import LibraryQuickInspector from '@/components/library/LibraryQuickInspector.vue';
import MassEditModal from '@/components/library/MassEditModal.vue';
import { useAuthStore } from '@/stores/auth';

const browseMock = vi.fn();
const listLibrariesMock = vi.fn().mockResolvedValue([]);
const upsertMovieMock = vi.fn().mockResolvedValue({ id: '99' });
const refreshMediaMetadataMock = vi.fn().mockResolvedValue({ id: '99' });
const getMediaMock = vi.fn().mockResolvedValue({ id: '10', title: 'Arrival', overview: 'First contact.' });
const getTargetMock = vi.fn().mockResolvedValue({
  summary: { id: '100', monitored: true, quality_profile_id: '1' },
  files: [],
  episodes: [],
});
const createTargetMock = vi.fn().mockResolvedValue({ summary: { id: '200' } });
const listTargetsMock = vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 100, has_more: false });
const bulkEditTargetsMock = vi.fn().mockResolvedValue([]);
const deleteTargetMock = vi.fn().mockResolvedValue(undefined);
const applyOrganizeBulkMock = vi.fn().mockResolvedValue({ job_id: '777' });
const automaticSearchMock = vi.fn().mockResolvedValue({
  version_target_id: '100',
  query_used: 'Arrival',
  has_quality_profile: true,
  indexers_queried: 1,
  indexer_errors: [],
  releases: [],
  grabbed: 1,
  delayed: 0,
  grab_errors: [],
});

const bulkAutoSearchMock = vi.fn().mockResolvedValue({
  job_id: '888',
  kind: 'target_search',
  deduplicated: false,
});
const previewRoutingReconcileMock = vi.fn().mockResolvedValue([]);
const applyRoutingReconcileMock = vi.fn().mockResolvedValue({
  job_id: '909',
  kind: 'routing_reconcile_apply',
  deduplicated: false,
});

vi.mock('@/api/routing', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/routing')>();
  return {
    ...actual,
    previewRoutingReconcile: (...args: unknown[]) => previewRoutingReconcileMock(...args),
    applyRoutingReconcile: (...args: unknown[]) => applyRoutingReconcileMock(...args),
  };
});

vi.mock('@/api/acquisition', () => ({
  automaticSearch: (...args: unknown[]) => automaticSearchMock(...args),
  bulkAutoSearch: (...args: unknown[]) => bulkAutoSearchMock(...args),
}));

vi.mock('@/api/mediaManagement', () => ({
  applyOrganizeBulk: (...args: unknown[]) => applyOrganizeBulkMock(...args),
}));

vi.mock('@/api/libraries', () => ({
  browseLibrary: (...args: unknown[]) => browseMock(...args),
  scanLibrary: vi.fn().mockResolvedValue({ job_id: '1', kind: 'library_scan', deduplicated: false }),
  listLibraries: (...args: unknown[]) => listLibrariesMock(...args),
  listVirtualLibraries: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/media', () => ({
  listGenres: vi.fn().mockResolvedValue([{ id: '1', name: 'Sci-Fi' }]),
  getMedia: (...args: unknown[]) => getMediaMock(...args),
  rescanMedia: vi.fn().mockResolvedValue({ job_id: '2' }),
  lookupMedia: vi.fn().mockResolvedValue([]),
  refreshMediaMetadata: (...args: unknown[]) => refreshMediaMetadataMock(...args),
  upsertMovie: (...args: unknown[]) => upsertMovieMock(...args),
  upsertSeries: vi.fn().mockResolvedValue({ id: '100' }),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([
    { id: '1', name: '1080p HD' },
    { id: '2', name: '4K Remux' },
  ]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([{ id: '1', name: '4k' }]),
}));

vi.mock('@/api/targets', () => ({
  listTargets: (...args: unknown[]) => listTargetsMock(...args),
  createTarget: (...args: unknown[]) => createTargetMock(...args),
  getTarget: (...args: unknown[]) => getTargetMock(...args),
  updateTarget: vi.fn(),
  bulkEditTargets: (...args: unknown[]) => bulkEditTargetsMock(...args),
  deleteTarget: (...args: unknown[]) => deleteTargetMock(...args),
}));

const sampleBrowse = {
  items: [
    {
      version_target_id: '100',
      media_item_id: '10',
      library_id: '1',
      media_type: 'movie',
      title: 'Arrival',
      sort_title: 'arrival',
      year: 2016,
      status: 'released',
      poster_url: null,
      label: 'Default',
      monitored: true,
      quality_profile_id: '1',
      file_count: 1,
      total_size_bytes: 24_000_000_000,
      monitored_episode_count: 0,
      available_episode_count: 0,
      missing_monitored_count: 0,
      best_resolution: '2160p',
      best_hdr: 'DV',
      cutoff_met: true,
      created_at: '2026-01-01T00:00:00Z',
    },
  ],
  total: 1,
  page: 1,
  page_size: 120,
  has_more: false,
  total_size_bytes: 24_000_000_000,
  missing_count: 0,
  facets: {
    media_types: [{ value: 'movie', count: 1 }],
    resolutions: [{ value: '2160p', count: 1 }],
    hdr_formats: [{ value: 'DV', count: 1 }],
    statuses: [{ value: 'released', count: 1 }],
    labels: [
      { value: 'Default', count: 1 },
      { value: '4K', count: 2 },
    ],
    monitored_count: 1,
    unmonitored_count: 0,
  },
  scrubber: [{ letter: 'A', count: 1, offset: 0 }],
};

describe('MassEditModal, AddMediaModal & LibraryQuickInspector', () => {
  function mockMatchMedia(width: number): void {
    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      configurable: true,
      value: vi.fn().mockImplementation((query: string) => {
        const match = query.match(/min-width:\s*(\d+)px/);
        const minWidth = match ? Number(match[1]) : 0;
        return {
          matches: width >= minWidth,
          media: query,
          onchange: null,
          addListener: vi.fn(),
          removeListener: vi.fn(),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
          dispatchEvent: vi.fn(),
        };
      }),
    });
  }

  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
    browseMock.mockReset();
    browseMock.mockResolvedValue(sampleBrowse);
    mockMatchMedia(1280);
  });

  it('supports one-click multi-library add in AddMediaModal', async () => {
    createTargetMock.mockClear();
    upsertMovieMock.mockClear().mockResolvedValue({ id: '99' });
    listLibrariesMock.mockResolvedValueOnce([
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        default_quality_profile_id: '1',
        root_folders: [{ id: '10', library_id: '1', path: '/mnt/media/movies', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
      },
      {
        id: '2',
        name: '4K Movies',
        media_type: 'movie',
        enabled: true,
        default_quality_profile_id: '2',
        root_folders: [{ id: '20', library_id: '2', path: '/mnt/media/4k', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
      },
    ]);

    const wrapper = mount(AddMediaModal, {
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Dune',
          year: 2021,
          tmdb_id: 438631,
          overview: 'Desert planet.',
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      // Click "+ Add Version" to add the second compatible library ("4K Movies") alongside "Movies"
      const dialog = document.body.querySelector('[role="dialog"]');
      expect(dialog).not.toBeNull();
      const addVersionBtn = dialog!.querySelector('[data-testid="add-version-btn"]') as HTMLButtonElement;
      expect(addVersionBtn).not.toBeNull();
      addVersionBtn.click();
      await flushPromises();

      const submitBtn = dialog!.querySelector('[data-testid="add-media-submit-btn"]') as HTMLButtonElement;
      expect(submitBtn).not.toBeNull();
      expect(submitBtn.textContent).toContain('Add 2 Versions');
      submitBtn.click();
      await flushPromises();

      expect(upsertMovieMock).toHaveBeenCalledTimes(1);
      expect(createTargetMock).toHaveBeenCalledTimes(2);
      expect(createTargetMock).toHaveBeenNthCalledWith(
        1,
        '99',
        expect.objectContaining({ library_id: '1', root_folder_id: '10', label: 'Movies', quality_profile_id: '1' }),
      );
      expect(createTargetMock).toHaveBeenNthCalledWith(
        2,
        '99',
        expect.objectContaining({ library_id: '2', root_folder_id: '20', label: '4K Movies', quality_profile_id: '2' }),
      );
    } finally {
      wrapper.unmount();
    }
  });

  it('keeps non-destructive actions in Read-Only Safe Mode, enforces MassEdit permissions & partial errors, and runs Auto Search in Quick Inspector', async () => {
    bulkEditTargetsMock.mockClear().mockResolvedValue([]);
    deleteTargetMock.mockClear().mockResolvedValue(undefined);
    automaticSearchMock.mockClear().mockResolvedValue({
      version_target_id: '100',
      query_used: 'Arrival',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      releases: [{ accepted: true }],
      grabbed: 1,
      delayed: 0,
      grab_errors: [],
    });

    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'manager',
      email: 'mgr@test.local',
      roles: ['Manager'],
      permissions: ['library.view', 'library.manage', 'library.delete'],
      read_only_mode: true,
    });
    auth.readOnlyMode = true;

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/library/:libraryId', component: LibraryView },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/library/1');
    await router.isReady();

    const wrapper = mount(LibraryView, {
      props: { libraryId: '1', virtualLibraryId: null },
      global: { plugins: [i18n, router] },
    });
    await flushPromises();

    // Non-destructive actions remain visible in Read-Only Safe Mode
    const selectBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Select');
    expect(selectBtn).toBeDefined();
    expect(wrapper.findAll('button').some((b) => b.text().trim() === 'Scan')).toBe(true);

    // Enter select mode, verify sticky select-mode bar, select loaded, open Mass Edit
    await selectBtn!.trigger('click');
    const selectBar = wrapper.find('[data-select-mode-bar]');
    expect(selectBar.exists()).toBe(true);
    expect(selectBar.classes()).toContain('sticky');
    const selectLoadedBtn = selectBar.findAll('button').find((b) => b.text().includes('Select Loaded'));
    await selectLoadedBtn!.trigger('click');
    expect(selectBar.text()).toContain('Deselect Loaded');
    const massEditBtn = selectBar.findAll('button').find((b) => b.text().trim() === 'Mass Edit');
    await massEditBtn!.trigger('click');
    await flushPromises();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    expect(dialog).not.toBeNull();

    // Apply Changes disabled when no fields changed
    const applyBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Apply Changes'),
    ) as HTMLButtonElement;
    expect(applyBtn.disabled).toBe(true);

    // Auto-Search Selected disabled without queue.manage
    const bulkSearchBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Auto-Search Selected'),
    ) as HTMLButtonElement;
    expect(bulkSearchBtn.disabled).toBe(true);
    expect(bulkSearchBtn.getAttribute('title')).toContain('queue.manage');

    // Remove Selected visible with library.delete, delete-files checkbox disabled in Read-Only mode
    const removeBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Remove Selected'),
    ) as HTMLButtonElement;
    removeBtn.click();
    await flushPromises();
    const deleteFilesCheckbox = dialog.querySelector('input[type="checkbox"]') as HTMLInputElement;
    expect(deleteFilesCheckbox.disabled).toBe(true);

    // Clear Quality Profile enables Apply Changes and submits quality_profile_id: null
    const selects = Array.from(dialog.querySelectorAll('select')) as HTMLSelectElement[];
    const profileSelect = selects[1]!;
    profileSelect.value = '__clear__';
    profileSelect.dispatchEvent(new Event('change'));
    await flushPromises();
    expect(applyBtn.disabled).toBe(false);
    applyBtn.click();
    await flushPromises();

    expect(bulkEditTargetsMock).toHaveBeenCalledWith(
      expect.objectContaining({
        target_ids: ['100'],
        quality_profile_id: null,
      }),
    );

    // Grant queue.manage and verify Split Studio Quick Inspector Search calls automaticSearch
    auth.principal!.permissions.push('queue.manage');
    const splitBtn = wrapper.find('button[title="Split Studio"]');
    await splitBtn.trigger('click');
    await flushPromises();

    const inspectorSearchBtn = wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Search');
    expect(inspectorSearchBtn).toBeDefined();
    await inspectorSearchBtn!.trigger('click');
    await flushPromises();

    expect(automaticSearchMock).toHaveBeenCalledWith({ version_target_id: '100' });
    expect(wrapper.text()).toContain('Grabbed 1.');

    wrapper.unmount();
  });

  it('hydrates TMDB metadata before creating targets, filters disabled libraries, and gates searchOnAdd on queue.manage in AddMediaModal', async () => {
    const callOrder: string[] = [];
    upsertMovieMock.mockReset().mockImplementation(async () => {
      callOrder.push('upsertMovie');
      return { id: '333' };
    });
    refreshMediaMetadataMock.mockReset().mockImplementation(async () => {
      callOrder.push('refreshMediaMetadata');
      return { id: '333' };
    });
    createTargetMock.mockReset().mockImplementation(async () => {
      callOrder.push('createTarget');
      return { summary: { id: '444' } };
    });
    listLibrariesMock.mockResolvedValueOnce([
      {
        id: '1',
        name: 'Active Movies',
        media_type: 'movie',
        enabled: true,
        default_quality_profile_id: '1',
        root_folders: [{ id: '10', library_id: '1', path: '/mnt/movies', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
      },
      {
        id: '2',
        name: 'Disabled Movies',
        media_type: 'movie',
        enabled: false,
        default_quality_profile_id: '1',
        root_folders: [{ id: '20', library_id: '2', path: '/mnt/disabled', is_default: true }],
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
      },
    ]);

    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000002',
      username: 'curator',
      email: null,
      roles: ['Manager'],
      permissions: ['library.view', 'library.manage'], // intentionally no queue.manage
      read_only_mode: false,
    });

    const wrapper = mount(AddMediaModal, {
      attachTo: document.body,
      props: {
        open: false,
        mediaType: 'movie',
        initialSelection: {
          media_type: 'movie',
          title: 'Interstellar',
          year: 2014,
          tmdb_id: 157336,
          tvdb_id: null,
          imdb_id: null,
          poster_url: null,
          overview: 'Beyond the wormhole.',
          local_media_item_id: null,
        },
      },
      global: { plugins: [i18n] },
    });

    try {
      await wrapper.setProps({ open: true });
      await flushPromises();

      const dialog = document.body.querySelector('[role="dialog"]')!;
      expect(dialog.textContent).toContain('Active Movies');
      expect(dialog.textContent).not.toContain('Disabled Movies');

      const searchCheckbox = Array.from(dialog.querySelectorAll('input[type="checkbox"]')).at(-1) as HTMLInputElement;
      expect(searchCheckbox.disabled).toBe(true);
      expect(searchCheckbox.checked).toBe(false);

      const submitBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Add to Library'),
      ) as HTMLButtonElement;
      submitBtn.click();
      await flushPromises();

      expect(callOrder).toEqual(['upsertMovie', 'refreshMediaMetadata', 'createTarget']);
      expect(refreshMediaMetadataMock).toHaveBeenCalledWith('333');
      expect(createTargetMock).toHaveBeenCalledWith(
        '333',
        expect.objectContaining({
          library_id: '1',
          search_on_add: false,
        }),
      );
    } finally {
      wrapper.unmount();
    }
  });

  it('MassEditModal emits removed only for succeeded IDs on partial delete failure and blocks same-tag conflict', async () => {
    deleteTargetMock
      .mockReset()
      .mockResolvedValueOnce(undefined)
      .mockRejectedValueOnce(new Error('Disk busy'));

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [{ id: '1', name: '1080p HD' } as never],
        tags: [{ id: '1', name: '4k' } as never],
        recycleBinPath: '/mnt/recycle',
        canDelete: true,
        canGrab: true,
        readOnlyMode: false,
      },
      global: { plugins: [i18n] },
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;

      // Organize & Rename button requires confirmation before queueing bulk organize job
      applyOrganizeBulkMock.mockClear();
      const organizeBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Organize & Rename'),
      ) as HTMLButtonElement;
      expect(organizeBtn).toBeDefined();
      expect(organizeBtn.disabled).toBe(false);
      organizeBtn.click();
      await flushPromises();
      expect(applyOrganizeBulkMock).not.toHaveBeenCalled();

      const confirmOrganizeBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Confirm Organize & Rename'),
      ) as HTMLButtonElement;
      expect(confirmOrganizeBtn).toBeDefined();
      confirmOrganizeBtn.click();
      await flushPromises();
      expect(applyOrganizeBulkMock).toHaveBeenCalledWith({ target_ids: ['100', '200'] });
      expect(dialog.textContent).toContain('job #777');

      // Selecting same tag for Add and Remove triggers conflict warning and disables Apply
      const addTagSelect = dialog.querySelector('#mass-edit-add-tag') as HTMLSelectElement;
      const removeTagSelect = dialog.querySelector('#mass-edit-remove-tag') as HTMLSelectElement;
      addTagSelect.value = '1';
      addTagSelect.dispatchEvent(new Event('change'));
      removeTagSelect.value = '1';
      removeTagSelect.dispatchEvent(new Event('change'));
      await flushPromises();
      expect(dialog.textContent).toContain('cannot be the same tag');
      const applyBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Apply Changes'),
      ) as HTMLButtonElement;
      expect(applyBtn.disabled).toBe(true);

      // Open remove confirm, check delete-files to see Recycle Bin hint, confirm partial failure
      const removeBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Remove Selected'),
      ) as HTMLButtonElement;
      removeBtn.click();
      await flushPromises();

      const deleteFilesCb = dialog.querySelector('input[type="checkbox"]') as HTMLInputElement;
      deleteFilesCb.click();
      await flushPromises();
      expect(dialog.textContent).toContain('/mnt/recycle');

      const confirmBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Confirm Remove'),
      ) as HTMLButtonElement;
      confirmBtn.click();
      await flushPromises();

      expect(wrapper.emitted('removed')).toEqual([[['100']]]);
      expect(wrapper.emitted('close')).toBeUndefined();
      expect(dialog.textContent).toContain('Removed 1 of 2; 1 failed');
    } finally {
      wrapper.unmount();
    }
  });

  it('LibraryQuickInspector discards stale responses when switching cards rapidly', async () => {
    let resolveFirstMedia!: (v: unknown) => void;
    let resolveFirstTarget!: (v: unknown) => void;
    getMediaMock
      .mockReset()
      .mockImplementationOnce(() => new Promise((r) => { resolveFirstMedia = r; }))
      .mockResolvedValueOnce({ id: '20', title: 'Dune', overview: 'Fresh overview for Dune.' });
    getTargetMock
      .mockReset()
      .mockImplementationOnce(() => new Promise((r) => { resolveFirstTarget = r; }))
      .mockResolvedValueOnce({
        summary: {
          id: '200',
          label: 'Default',
          monitored: true,
          cutoff_met: true,
          file_count: 1,
          total_size_bytes: 10_000_000_000,
          missing_monitored_count: 0,
          monitored_episode_count: 0,
          available_episode_count: 0,
          quality_profile_id: '1',
          best_resolution: '2160p',
          best_hdr: 'DV',
        },
        files: [],
        episodes: [],
      });

    const cardA = { ...sampleBrowse.items[0], version_target_id: '100', media_item_id: '10', title: 'Arrival' };
    const cardB = { ...sampleBrowse.items[0], version_target_id: '200', media_item_id: '20', title: 'Dune' };

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div />' } },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();

    const wrapper = mount(LibraryQuickInspector, {
      props: { open: true, card: cardA as never, mode: 'docked' },
      global: { plugins: [i18n, router] },
    });

    // Switch immediately to cardB before cardA's promises settle
    await wrapper.setProps({ card: cardB as never });
    await flushPromises();
    expect(wrapper.text()).toContain('Fresh overview for Dune.');

    // Now resolve cardA's stale response late — it must NOT overwrite cardB
    resolveFirstMedia({ id: '10', title: 'Arrival', overview: 'STALE overview for Arrival.' });
    resolveFirstTarget({ summary: { id: '100', monitored: false }, files: [], episodes: [] });
    await flushPromises();

    expect(wrapper.text()).toContain('Fresh overview for Dune.');
    expect(wrapper.text()).not.toContain('STALE overview for Arrival.');

    wrapper.unmount();
  });

  it('MassEditModal Apply & Search saves edits before queueing background search and closes immediately', async () => {
    const order: string[] = [];
    bulkEditTargetsMock.mockReset().mockImplementation(async () => {
      order.push('bulkEditTargets');
      return [];
    });
    bulkAutoSearchMock.mockReset().mockImplementation(async () => {
      order.push('bulkAutoSearch');
      return { job_id: '888', kind: 'target_search', deduplicated: false };
    });

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [
          { id: '1', name: '1080p HD' } as never,
          { id: '2', name: '4K Remux' } as never,
        ],
        tags: [],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const applyAndSearchBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Apply & Search'),
      ) as HTMLButtonElement;
      expect(applyAndSearchBtn).toBeDefined();
      expect(applyAndSearchBtn.disabled).toBe(true);

      // Change Quality Profile -> Apply & Search becomes enabled
      const profileSelect = dialog.querySelector('#mass-edit-profile') as HTMLSelectElement;
      profileSelect.value = '2';
      profileSelect.dispatchEvent(new Event('change'));
      await flushPromises();
      expect(applyAndSearchBtn.disabled).toBe(false);

      applyAndSearchBtn.click();
      await flushPromises();

      expect(order).toEqual(['bulkEditTargets', 'bulkAutoSearch']);
      expect(bulkEditTargetsMock).toHaveBeenCalledWith(
        expect.objectContaining({
          target_ids: ['100', '200'],
          quality_profile_id: '2',
        }),
      );
      expect(bulkAutoSearchMock).toHaveBeenCalledWith({ target_ids: ['100', '200'] });
      expect(wrapper.emitted('searchQueued')).toEqual([[{ jobId: '888', count: 2 }]]);
      expect(wrapper.emitted('saved')).toHaveLength(1);
      expect(wrapper.emitted('close')).toHaveLength(1);
    } finally {
      wrapper.unmount();
    }
  });

  it('MassEditModal standalone Auto-Search Selected queues background job and closes modal', async () => {
    bulkAutoSearchMock.mockReset().mockResolvedValue({
      job_id: '889',
      kind: 'target_search',
      deduplicated: false,
    });

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [],
        tags: [],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const autoSearchBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Auto-Search Selected'),
      ) as HTMLButtonElement;
      autoSearchBtn.click();
      await flushPromises();

      const confirmBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Start Auto-Search'),
      ) as HTMLButtonElement;
      confirmBtn.click();
      await flushPromises();

      expect(bulkAutoSearchMock).toHaveBeenCalledWith({ target_ids: ['100', '200'] });
      expect(wrapper.emitted('searchQueued')).toEqual([[{ jobId: '889', count: 2 }]]);
      expect(wrapper.emitted('close')).toHaveLength(1);
    } finally {
      wrapper.unmount();
    }
  });

  it('filters by Version Label in Filters drawer and updates Version Label in MassEditModal', async () => {
    mockMatchMedia(1280);
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/library/:libraryId', component: LibraryView },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/library/1');
    await router.isReady();

    const viewWrapper = mount(LibraryView, {
      props: { libraryId: '1', virtualLibraryId: null },
      global: { plugins: [i18n, router] },
    });
    await flushPromises();

    // Open Filters drawer and select Version Label = 4K
    const filtersBtn = viewWrapper.findAll('button').find((b) => b.text().includes('Filters'));
    await filtersBtn!.trigger('click');
    await flushPromises();

    const labelSelect = viewWrapper.find('select[aria-label="Filter by version label"]');
    expect(labelSelect.exists()).toBe(true);
    await labelSelect.setValue('4K');
    await flushPromises();

    expect(browseMock.mock.calls.at(-1)?.[0]).toMatchObject({
      library_id: 1,
      label: '4K',
    });
    expect(router.currentRoute.value.query.label).toBe('4K');
    viewWrapper.unmount();

    // MassEditModal sends trimmed version label in bulkEditTargets payload
    bulkEditTargetsMock.mockReset().mockResolvedValue([]);
    const modalWrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [],
        tags: [],
        suggestedLabels: ['Default', '4K'],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });
    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const labelInput = dialog.querySelector('#mass-edit-version-label') as HTMLInputElement;
      expect(labelInput).not.toBeNull();
      labelInput.value = '  4K  ';
      labelInput.dispatchEvent(new Event('input'));
      await flushPromises();

      const applyBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Apply Changes'),
      ) as HTMLButtonElement;
      expect(applyBtn.disabled).toBe(false);
      applyBtn.click();
      await flushPromises();

      expect(bulkEditTargetsMock).toHaveBeenCalledWith(
        expect.objectContaining({
          target_ids: ['100', '200'],
          label: '4K',
        }),
      );
    } finally {
      modalWrapper.unmount();
    }
  });

  it('MassEditModal snapshots targetIds so mid-flight SSE pruning cannot drop targets during Apply & Search', async () => {
    bulkAutoSearchMock.mockReset().mockResolvedValue({
      job_id: '890',
      kind: 'target_search',
      deduplicated: false,
    });

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [{ id: '2', name: '4K Remux' } as never],
        tags: [],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });

    bulkEditTargetsMock.mockReset().mockImplementation(async () => {
      // Simulate SSE media.updated triggering pruneSelection() while bulkEditTargets is in flight.
      await wrapper.setProps({ targetIds: [] });
      return [];
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const profileSelect = dialog.querySelector('#mass-edit-profile') as HTMLSelectElement;
      profileSelect.value = '2';
      profileSelect.dispatchEvent(new Event('change'));
      await flushPromises();

      const applyAndSearchBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Apply & Search'),
      ) as HTMLButtonElement;
      applyAndSearchBtn.click();
      await flushPromises();

      expect(bulkEditTargetsMock).toHaveBeenCalledWith(
        expect.objectContaining({ target_ids: ['100', '200'], quality_profile_id: '2' }),
      );
      expect(bulkAutoSearchMock).toHaveBeenCalledWith({ target_ids: ['100', '200'] });
      expect(wrapper.emitted('searchQueued')).toEqual([[{ jobId: '890', count: 2 }]]);
    } finally {
      wrapper.unmount();
    }
  });

  it('MassEditModal Auto-Search Selected saves unsaved profile edits first by default', async () => {
    const order: string[] = [];
    bulkEditTargetsMock.mockReset().mockImplementation(async () => {
      order.push('bulkEditTargets');
      return [];
    });
    bulkAutoSearchMock.mockReset().mockImplementation(async () => {
      order.push('bulkAutoSearch');
      return { job_id: '891', kind: 'target_search', deduplicated: false };
    });

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ['100', '200'],
        profiles: [{ id: '2', name: '4K Remux' } as never],
        tags: [],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const profileSelect = dialog.querySelector('#mass-edit-profile') as HTMLSelectElement;
      profileSelect.value = '2';
      profileSelect.dispatchEvent(new Event('change'));
      await flushPromises();

      const autoSearchBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Auto-Search Selected'),
      ) as HTMLButtonElement;
      autoSearchBtn.click();
      await flushPromises();

      const confirmBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Save & Start Auto-Search'),
      ) as HTMLButtonElement;
      expect(confirmBtn).toBeDefined();
      expect(
        Array.from(dialog.querySelectorAll('button')).some((b) =>
          b.textContent?.includes('Search Without Saving'),
        ),
      ).toBe(false);
      confirmBtn.click();
      await flushPromises();

      expect(order).toEqual(['bulkEditTargets', 'bulkAutoSearch']);
      expect(bulkEditTargetsMock).toHaveBeenCalledWith(
        expect.objectContaining({ target_ids: ['100', '200'], quality_profile_id: '2' }),
      );
      expect(bulkAutoSearchMock).toHaveBeenCalledWith({ target_ids: ['100', '200'] });
    } finally {
      wrapper.unmount();
    }
  });

  it('MassEditModal chunks edits into batches of 100 and skips already-saved targets on retry', async () => {
    const ids = Array.from({ length: 150 }, (_, idx) => String(idx + 1));
    bulkEditTargetsMock
      .mockReset()
      .mockResolvedValueOnce([])
      .mockRejectedValueOnce(new Error('Request timed out'))
      .mockResolvedValueOnce([]);

    const wrapper = mount(MassEditModal, {
      attachTo: document.body,
      props: {
        open: true,
        targetIds: ids,
        profiles: [{ id: '2', name: '4K Remux' } as never],
        tags: [],
        canGrab: true,
      },
      global: { plugins: [i18n] },
    });

    try {
      await flushPromises();
      const dialog = document.body.querySelector('[role="dialog"]')!;
      const profileSelect = dialog.querySelector('#mass-edit-profile') as HTMLSelectElement;
      profileSelect.value = '2';
      profileSelect.dispatchEvent(new Event('change'));
      await flushPromises();

      const applyBtn = Array.from(dialog.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Apply Changes'),
      ) as HTMLButtonElement;
      applyBtn.click();
      await flushPromises();

      expect(bulkEditTargetsMock).toHaveBeenCalledTimes(2);
      expect(bulkEditTargetsMock.mock.calls[0]?.[0].target_ids).toHaveLength(100);
      expect(bulkEditTargetsMock.mock.calls[1]?.[0].target_ids).toHaveLength(50);
      expect(dialog.textContent).toContain('Saved 100 of 150 target(s)');
      expect(dialog.textContent).toContain('Request timed out');

      // Retry should send only the remaining 50 targets
      applyBtn.click();
      await flushPromises();

      expect(bulkEditTargetsMock).toHaveBeenCalledTimes(3);
      expect(bulkEditTargetsMock.mock.calls[2]?.[0].target_ids).toHaveLength(50);
      expect(wrapper.emitted('close')).toHaveLength(1);
    } finally {
      wrapper.unmount();
    }
  });

  it('MassEditModal exposes Move Now when tag edit triggers a routing rule match', async () => {
    bulkEditTargetsMock.mockResolvedValueOnce([]);
    previewRoutingReconcileMock.mockResolvedValueOnce([
      {
        version_target_id: '101',
        media_item_id: '11',
        media_type: 'series',
        title: 'Fallout',
        year: 2024,
        current_library_id: '1',
        current_library_name: 'TV Shows',
        current_root_folder_id: '1',
        current_root_folder_path: '/data/media/tv',
        current_folder_path: 'Fallout (2024)',
        current_label: 'Default',
        routing_mode: 'auto',
        matched_rule_id: '5',
        matched_rule_name: '4K Tag Rule',
        dest_library_id: '2',
        dest_library_name: 'TV 4K',
        dest_root_folder_id: '2',
        dest_root_folder_path: '/data/media/tv-4k',
        suggested_folder_path: 'Fallout (2024)',
        suggested_label: null,
        file_count: 16,
        total_size_bytes: 29_000_000_000,
        collision: { level: 'none', reason: null },
        existing_siblings: [],
      },
      {
        // Unrelated target not in this mass edit — must be filtered out
        version_target_id: '999',
        media_item_id: '99',
        media_type: 'series',
        title: 'Other Show',
        year: 2020,
        current_library_id: '1',
        current_library_name: 'TV Shows',
        current_root_folder_id: '1',
        current_root_folder_path: '/data/media/tv',
        current_folder_path: 'Other Show (2020)',
        current_label: 'Default',
        routing_mode: 'auto',
        matched_rule_id: '5',
        matched_rule_name: '4K Tag Rule',
        dest_library_id: '2',
        dest_library_name: 'TV 4K',
        dest_root_folder_id: '2',
        dest_root_folder_path: '/data/media/tv-4k',
        suggested_folder_path: 'Other Show (2020)',
        suggested_label: null,
        file_count: 1,
        total_size_bytes: 1_000_000,
        collision: { level: 'none', reason: null },
        existing_siblings: [],
      },
    ]);

    const wrapper = mount(MassEditModal, {
      props: {
        open: true,
        targetIds: ['101', '102'],
        mediaType: 'series',
        tags: [{ id: '1', name: '4k' } as never],
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Select "4k" in Add Tag select
    const selects = wrapper.findAll('select');
    const addTagSelect = selects.find((s) => s.text().includes('4k'));
    expect(addTagSelect).toBeDefined();
    await addTagSelect!.setValue('1');
    await flushPromises();

    const applyBtn = wrapper.findAll('button').find((b) => b.text().includes('Apply Changes'));
    expect(applyBtn).toBeDefined();
    await applyBtn!.trigger('click');
    await flushPromises();

    expect(bulkEditTargetsMock).toHaveBeenCalledTimes(1);
    expect(previewRoutingReconcileMock).toHaveBeenCalledWith({ media_type: 'series' });
    // Modal stays open and displays Move Now for the 1 matched target (not the unrelated 999)
    expect(wrapper.emitted('close')).toBeFalsy();
    expect(wrapper.text()).toContain('Routing Rule Matched (1 target)');
    expect(wrapper.text()).toContain('Fallout');
    expect(wrapper.text()).toContain('4K Tag Rule');
    expect(wrapper.text()).not.toContain('Other Show');

    const moveNowBtn = wrapper.findAll('button').find((b) => b.text().includes('Move Now (1)'));
    expect(moveNowBtn).toBeDefined();
    await moveNowBtn!.trigger('click');
    await flushPromises();

    expect(applyRoutingReconcileMock).toHaveBeenCalledWith({
      items: [
        {
          version_target_id: '101',
          dest_library_id: '2',
          dest_root_folder_id: '2',
          dest_folder_path: 'Fallout (2024)',
          new_label: null,
          routed_by_rule_id: '5',
          collision_action: { action: 'fail' },
          move_files: true,
        },
      ],
    });
    expect(wrapper.emitted('close')).toBeTruthy();
    wrapper.unmount();
  });

  it('MassEditModal adapts fields by selection context (movies-only, TV/anime-only, and mixed)', async () => {
    const profiles = [
      { id: '1', name: 'Movie 4K', media_type: 'movie' } as never,
      { id: '2', name: 'TV 1080p', media_type: 'series' } as never,
      { id: '3', name: 'Anime Subs', media_type: 'anime' } as never,
      { id: '4', name: 'Universal', media_type: 'any' } as never,
    ];

    // 1. Movies-only: shows Minimum Availability, hides episodic controls
    const movieWrapper = mount(MassEditModal, {
      props: {
        open: true,
        targetIds: ['10', '11'],
        mediaType: 'movie',
        selectedMediaCounts: { movies: 2, series: 0, anime: 0 },
        profiles,
        tags: [],
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(movieWrapper.find('#mass-edit-min-avail').exists()).toBe(true);
    expect(movieWrapper.find('#mass-edit-monitor-preset').exists()).toBe(false);
    expect(movieWrapper.find('#mass-edit-monitor-new-items').exists()).toBe(false);
    expect(movieWrapper.find('#mass-edit-season-folders').exists()).toBe(false);
    expect(movieWrapper.find('#mass-edit-profile').text()).toContain('Movie 4K');
    expect(movieWrapper.find('#mass-edit-profile').text()).not.toContain('TV 1080p');
    movieWrapper.unmount();

    // 2. TV + Anime only (even with mediaType=null): hides Minimum Availability, shows episodic controls & submits them
    bulkEditTargetsMock.mockReset().mockResolvedValueOnce([]);
    const showWrapper = mount(MassEditModal, {
      props: {
        open: true,
        targetIds: ['20', '21', '22'],
        mediaType: null,
        selectedMediaCounts: { movies: 0, series: 2, anime: 1 },
        profiles,
        tags: [],
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(showWrapper.find('#mass-edit-min-avail').exists()).toBe(false);
    expect(showWrapper.find('#mass-edit-monitor-preset').exists()).toBe(true);
    expect(showWrapper.find('#mass-edit-monitor-new-items').exists()).toBe(true);
    expect(showWrapper.find('#mass-edit-season-folders').exists()).toBe(true);
    expect(showWrapper.find('#mass-edit-profile').text()).not.toContain('Movie 4K');
    expect(showWrapper.find('#mass-edit-profile').text()).toContain('TV 1080p');
    expect(showWrapper.find('#mass-edit-profile').text()).toContain('Anime Subs');

    await showWrapper.find('#mass-edit-monitor-preset').setValue('future');
    await showWrapper.find('#mass-edit-monitor-new-items').setValue('none');
    await showWrapper.find('#mass-edit-season-folders').setValue('false');
    await flushPromises();

    const applyBtn = showWrapper.findAll('button').find((b) => b.text().includes('Apply Changes'));
    expect(applyBtn).toBeDefined();
    await applyBtn!.trigger('click');
    await flushPromises();

    expect(bulkEditTargetsMock).toHaveBeenCalledWith(
      expect.objectContaining({
        target_ids: ['20', '21', '22'],
        monitor_preset: 'future',
        monitor_new_items: 'none',
        use_season_folders: false,
        minimum_availability: undefined,
      }),
    );
    showWrapper.unmount();

    // 3. Mixed Movies + Shows: shows mixed context note and scoped labels for both sets of fields
    const mixedWrapper = mount(MassEditModal, {
      props: {
        open: true,
        targetIds: ['10', '20', '21'],
        mediaType: null,
        selectedMediaCounts: { movies: 1, series: 2, anime: 0 },
        profiles,
        tags: [],
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(mixedWrapper.text()).toContain('Mixed selection (1 movie, 2 shows)');
    expect(mixedWrapper.text()).toContain('Minimum Availability (Movies)');
    expect(mixedWrapper.text()).toContain('Monitor Episodes (Shows)');
    expect(mixedWrapper.find('#mass-edit-min-avail').exists()).toBe(true);
    expect(mixedWrapper.find('#mass-edit-monitor-preset').exists()).toBe(true);
    mixedWrapper.unmount();
  });
});

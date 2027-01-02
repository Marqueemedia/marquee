/**
 * Vitest coverage for `ArrMigrationWizard` (Steps 1 -> 4 + secret clearing on start/unmount).
 */
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import ArrMigrationWizard from '@/components/settings/system/ArrMigrationWizard.vue';

const inspectArrSource = vi.fn();
const previewArrMigration = vi.fn();
const startArrMigration = vi.fn();
const listLibraries = vi.fn();
const getJob = vi.fn();
const cancelJob = vi.fn();

vi.mock('@/api/arrMigration', () => ({
  inspectArrSource: (...args: unknown[]) => inspectArrSource(...args),
  previewArrMigration: (...args: unknown[]) => previewArrMigration(...args),
  startArrMigration: (...args: unknown[]) => startArrMigration(...args),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => listLibraries(...args),
}));

vi.mock('@/api/system', () => ({
  getJob: (...args: unknown[]) => getJob(...args),
  cancelJob: (...args: unknown[]) => cancelJob(...args),
}));

vi.mock('@/composables/useSseEvent', () => ({
  useSseEvent: vi.fn(() => () => {}),
}));

const RouterLinkStub = {
  props: ['to'],
  template: '<a :href="to"><slot /></a>',
};

describe('ArrMigrationWizard', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('walks through all 4 steps, shows Prowlarr warning, and clears API key after start', async () => {
    inspectArrSource.mockResolvedValue({
      source_kind: 'radarr',
      status: { app_name: 'Radarr', instance_name: 'Radarr-4K', version: '5.16.0' },
      root_folders: [{ id: 1, path: '/movies-4k', free_space: 1000 }],
      tags_count: 2,
      quality_definitions_count: 1,
      custom_formats_count: 3,
      quality_profiles_count: 1,
      delay_profiles_count: 1,
      release_profiles_count: 0,
      remote_path_mappings_count: 0,
      movies_count: 42,
      movie_files_count: 40,
      series_count: 0,
      episode_files_count: 0,
      collections_count: 2,
      exclusions_count: 1,
      blocklist_total: 5,
      phase2_infra: {
        download_clients: 1,
        indexers: 3,
        prowlarr_indexers: 2,
        notifications: 1,
        import_lists: 0,
      },
      warnings: [],
    });

    listLibraries.mockResolvedValue([
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        root_folders: [{ id: '10', path: '/data/movies', is_default: true }],
      },
    ]);

    const zeroDiff = { to_create: 0, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 };
    previewArrMigration.mockResolvedValue({
      source_kind: 'radarr',
      status: { app_name: 'Radarr', instance_name: 'Radarr-4K', version: '5.16.0' },
      tags: { to_create: 2, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      custom_formats: { to_create: 3, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      quality_profiles: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      delay_profiles: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      release_profiles: zeroDiff,
      remote_path_mappings: zeroDiff,
      collections: { to_create: 2, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      media_items: { to_create: 42, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      version_targets: { to_create: 42, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      media_files: { to_create: 40, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      exclusions: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      blocklist: { to_create: 5, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
      phase2_infra: { download_clients: 1, indexers: 3, prowlarr_indexers: 2, notifications: 1, import_lists: 0 },
      root_mapping_issues: [],
      warnings: ['Detected 2 Prowlarr-managed indexer(s)'],
    });

    startArrMigration.mockResolvedValue({ job_id: '77', source_kind: 'radarr' });
    getJob.mockResolvedValue({
      id: '77',
      kind: 'arr_migration',
      state: 'succeeded',
      progress_current: 100,
      progress_total: 100,
      progress_message: 'Migration completed',
      result: {
        source_kind: 'radarr',
        instance_name: 'Radarr-4K',
        version: '5.16.0',
        tags: { to_create: 2, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        custom_formats: { to_create: 3, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        quality_profiles: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        delay_profiles: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        release_profiles: zeroDiff,
        remote_path_mappings: zeroDiff,
        collections: { to_create: 2, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        media_items: { to_create: 42, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        version_targets: { to_create: 42, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        media_files: { to_create: 40, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        exclusions: { to_create: 1, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        blocklist: { to_create: 5, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 },
        metadata_refresh_jobs_enqueued: 1,
        read_only_mode_enabled: false,
        warnings: [],
      },
    });

    const wrapper = mount(ArrMigrationWizard, {
      global: { stubs: { RouterLink: RouterLinkStub } },
    });

    await wrapper.find('#arr-mig-url').setValue('http://127.0.0.1:7878');
    await wrapper.find('#arr-mig-api-key').setValue('super-secret-key');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(inspectArrSource).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Radarr-4K');
    expect(wrapper.text()).toContain('Prowlarr-managed indexer');

    await wrapper.findAll('button').find((b) => b.text().includes('Continue to Mapping'))!.trigger('click');
    await flushPromises();
    expect(listLibraries).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('/movies-4k');

    await wrapper.findAll('button').find((b) => b.text().includes('Run Dry-Run Preview'))!.trigger('click');
    await flushPromises();
    expect(previewArrMigration).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Compatibility Warnings (1)');
    expect(wrapper.text()).toContain('42');

    await wrapper.findAll('button').find((b) => b.text().includes('Start Migration'))!.trigger('click');
    await flushPromises();
    expect(startArrMigration).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Migration completed from radarr');

    // Return to Step 1 via reset and confirm secret field is blank.
    await wrapper.findAll('button').find((b) => b.text().includes('Migrate Another Instance'))!.trigger('click');
    await flushPromises();
    expect((wrapper.find('#arr-mig-api-key').element as HTMLInputElement).value).toBe('');

    wrapper.unmount();
  });

  it('clears stale rootMappings on re-inspect and ignores out-of-order poll responses after terminal success', async () => {
    const zeroDiff = { to_create: 0, to_merge_or_reuse: 0, to_rename: 0, to_skip: 0 };
    const makeInspect = (kind: 'radarr' | 'sonarr', rootPath: string) => ({
      source_kind: kind,
      status: { app_name: kind === 'radarr' ? 'Radarr' : 'Sonarr', instance_name: kind, version: '5.0.0' },
      root_folders: [{ id: 1, path: rootPath, free_space: 1000 }],
      tags_count: 0,
      quality_definitions_count: 0,
      custom_formats_count: 0,
      quality_profiles_count: 0,
      delay_profiles_count: 0,
      release_profiles_count: 0,
      remote_path_mappings_count: 0,
      movies_count: kind === 'radarr' ? 1 : 0,
      movie_files_count: 0,
      series_count: kind === 'sonarr' ? 1 : 0,
      episode_files_count: 0,
      collections_count: 0,
      exclusions_count: 0,
      blocklist_total: 0,
      phase2_infra: { download_clients: 0, indexers: 0, prowlarr_indexers: 0, notifications: 0, import_lists: 0 },
      warnings: [],
    });

    inspectArrSource.mockResolvedValueOnce(makeInspect('radarr', '/old-radarr-root'));
    inspectArrSource.mockResolvedValueOnce(makeInspect('sonarr', '/new-sonarr-root'));
    listLibraries.mockResolvedValue([
      { id: '1', name: 'Movies', media_type: 'movie', root_folders: [{ id: '10', path: '/data/movies', is_default: true }] },
      { id: '2', name: 'Series', media_type: 'series', root_folders: [{ id: '20', path: '/data/series', is_default: true }] },
    ]);

    const wrapper = mount(ArrMigrationWizard, {
      global: { stubs: { RouterLink: RouterLinkStub } },
    });

    await wrapper.find('#arr-mig-url').setValue('http://127.0.0.1:7878');
    await wrapper.find('#arr-mig-api-key').setValue('key');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();
    await wrapper.findAll('button').find((b) => b.text().includes('Continue to Mapping'))!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('/old-radarr-root');

    // Back to Step 1 and re-inspect a Sonarr instance -> stale Radarr root must be cleared.
    await wrapper.findAll('button').find((b) => b.text().includes('Back'))!.trigger('click');
    await flushPromises();
    await wrapper.find('#arr-mig-url').setValue('http://127.0.0.1:8989');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();
    await wrapper.findAll('button').find((b) => b.text().includes('Continue to Mapping'))!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('/new-sonarr-root');
    expect(wrapper.text()).not.toContain('/old-radarr-root');

    // Verify transient poll error clears on success and late running poll does not regress terminal state.
    previewArrMigration.mockResolvedValue({
      source_kind: 'sonarr',
      status: { app_name: 'Sonarr', instance_name: 'sonarr', version: '4.0.0' },
      tags: zeroDiff, custom_formats: zeroDiff, quality_profiles: zeroDiff, delay_profiles: zeroDiff,
      release_profiles: zeroDiff, remote_path_mappings: zeroDiff, collections: zeroDiff,
      media_items: zeroDiff, version_targets: zeroDiff, media_files: zeroDiff, exclusions: zeroDiff, blocklist: zeroDiff,
      phase2_infra: { download_clients: 0, indexers: 0, prowlarr_indexers: 0, notifications: 0, import_lists: 0 },
      root_mapping_issues: [],
      warnings: [],
    });
    startArrMigration.mockResolvedValue({ job_id: '88', source_kind: 'sonarr' });
    let resolveLateRunning!: (val: unknown) => void;
    const lateRunningPromise = new Promise((resolve) => {
      resolveLateRunning = resolve;
    });
    getJob
      .mockImplementationOnce(() => lateRunningPromise)
      .mockRejectedValueOnce(new Error('transient network blip'))
      .mockResolvedValueOnce({
        id: '88',
        kind: 'arr_migration',
        state: 'succeeded',
        progress_current: 100,
        progress_total: 100,
        progress_message: 'Done',
        result: {
          source_kind: 'sonarr', instance_name: 'sonarr', version: '4.0.0',
          tags: zeroDiff, custom_formats: zeroDiff, quality_profiles: zeroDiff, delay_profiles: zeroDiff,
          release_profiles: zeroDiff, remote_path_mappings: zeroDiff, collections: zeroDiff,
          media_items: zeroDiff, version_targets: zeroDiff, media_files: zeroDiff, exclusions: zeroDiff, blocklist: zeroDiff,
          metadata_refresh_jobs_enqueued: 0, read_only_mode_enabled: false, warnings: [],
        },
      });
    await wrapper.findAll('button').find((b) => b.text().includes('Run Dry-Run Preview'))!.trigger('click');
    await flushPromises();

    vi.useFakeTimers();
    await wrapper.findAll('button').find((b) => b.text().includes('Start Migration'))!.trigger('click');
    await vi.advanceTimersByTimeAsync(2000); // triggers transient network error
    await vi.advanceTimersByTimeAsync(2000); // triggers succeeded poll
    await flushPromises();
    expect(wrapper.text()).toContain('Migration completed from sonarr');
    expect(wrapper.text()).not.toContain('transient network blip');

    // Late out-of-order running poll resolving after terminal succeeded must NOT regress UI.
    resolveLateRunning({
      id: '88',
      kind: 'arr_migration',
      state: 'running',
      progress_current: 45,
      progress_total: 100,
      progress_message: 'Still fetching...',
      result: null,
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Migration completed from sonarr');
    expect(wrapper.text()).not.toContain('Still fetching...');
    vi.useRealTimers();
    wrapper.unmount();
  });
});

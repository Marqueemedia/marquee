/**
 * Wave 9E regression specs for MediaManagementSettingsView, BulkOrganizeTab, and ImportExclusionsTab.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import BulkOrganizeTab from '@/components/settings/media-management/BulkOrganizeTab.vue';
import ImportExclusionsTab from '@/components/settings/media-management/ImportExclusionsTab.vue';
import MediaManagementSettingsView from '@/views/settings/MediaManagementSettingsView.vue';

const sseHandlers: Record<string, Array<(ev: unknown) => void>> = {};

vi.mock('@/composables/useSseEvent', () => ({
  useSseEvent: (eventName: string, handler: (ev: unknown) => void) => {
    (sseHandlers[eventName] ??= []).push(handler);
  },
}));

vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>();
  return {
    ...actual,
    onBeforeRouteLeave: vi.fn(),
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useRoute: () => ({ path: '/settings/media-management', query: {}, params: {} }),
  };
});

const mockConfig = {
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
  availability_delay_days: 0,
  extra_file_extensions: ['srt'],
  use_hardlinks: true,
  use_ffprobe: true,
  import_extra_files: true,
  unmonitor_deleted_media: false,
  delete_empty_folders: true,
  set_permissions: false,
  chmod_folder: '755',
  chmod_file: '644',
  chown_group: null,
  episode_title_required: 'never',
  metadata_nfo_enabled: false,
  metadata_nfo_movies: true,
  metadata_nfo_series: true,
  metadata_nfo_episodes: true,
  metadata_artwork_enabled: false,
  metadata_artwork_movies: true,
  metadata_artwork_series: true,
  metadata_artwork_seasons: true,
  metadata_artwork_overwrite: false,
};

const getMediaManagementConfig = vi.fn();
const putMediaManagementConfig = vi.fn();
const getNamingReference = vi.fn();
const previewNaming = vi.fn();
const previewOrganizeBulk = vi.fn();
const applyOrganizeBulk = vi.fn();
const applyOrganize = vi.fn();
const addImportExclusion = vi.fn();
const removeImportExclusion = vi.fn();
const listLibraries = vi.fn();
const getAutomationSettings = vi.fn();
const putAutomationSettings = vi.fn();
const getJob = vi.fn();

vi.mock('@/api/mediaManagement', () => ({
  getMediaManagementConfig: (...args: unknown[]) => getMediaManagementConfig(...args),
  putMediaManagementConfig: (...args: unknown[]) => putMediaManagementConfig(...args),
  getNamingReference: (...args: unknown[]) => getNamingReference(...args),
  previewNaming: (...args: unknown[]) => previewNaming(...args),
  previewOrganizeBulk: (...args: unknown[]) => previewOrganizeBulk(...args),
  applyOrganizeBulk: (...args: unknown[]) => applyOrganizeBulk(...args),
  applyOrganize: (...args: unknown[]) => applyOrganize(...args),
  cleanupRecycleBin: vi.fn().mockResolvedValue({ job_id: '1' }),
  addImportExclusion: (...args: unknown[]) => addImportExclusion(...args),
  removeImportExclusion: (...args: unknown[]) => removeImportExclusion(...args),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => listLibraries(...args),
}));

vi.mock('@/api/settings', () => ({
  getAutomationSettings: (...args: unknown[]) => getAutomationSettings(...args),
  putAutomationSettings: (...args: unknown[]) => putAutomationSettings(...args),
}));

vi.mock('@/api/system', () => ({
  cancelJob: vi.fn().mockResolvedValue(undefined),
  getJob: (...args: unknown[]) => getJob(...args),
  triggerArtworkSync: vi.fn().mockResolvedValue({ job_id: '2' }),
}));

function setAuth(permissions: string[], readOnlyMode = false): ReturnType<typeof useAuthStore> {
  const auth = useAuthStore();
  auth.$patch({
    principal: {
      user_id: '1',
      username: 'tester',
      email: null,
      permissions,
      roles: [],
      read_only_mode: readOnlyMode,
    },
  });
  return auth;
}

describe('Wave 9E Media Management UI hardening', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    for (const k of Object.keys(sseHandlers)) delete sseHandlers[k];
    getMediaManagementConfig.mockResolvedValue({ ...mockConfig });
    putMediaManagementConfig.mockImplementation(async (b: typeof mockConfig) => ({ ...b }));
    getNamingReference.mockResolvedValue({
      tokens: [],
      presets: null,
      ffprobe_available: true,
      read_only_env_locked: false,
    });
    previewNaming.mockResolvedValue({
      movie_folder: 'M',
      movie_file: 'M.mkv',
      series_folder: 'S',
      season_folder: 'Season 01',
      specials_folder: 'Specials',
      standard_episode: 'E01.mkv',
      daily_episode: '2025.mkv',
      anime_episode: '01.mkv',
    });
    listLibraries.mockResolvedValue([]);
    getAutomationSettings.mockResolvedValue({
      warn_on_copy_fallback: true,
    });
    putAutomationSettings.mockImplementation(async (b: unknown) => b);
    previewOrganizeBulk.mockResolvedValue({
      total_targets_scanned: 1,
      targets_needing_rename: 1,
      files_to_rename: 1,
      clean_targets: 0,
      total: 1,
      page: 1,
      page_size: 50,
      has_more: false,
      items: [
        {
          version_target_id: '10',
          title: 'Dune',
          year: 2021,
          label: 'Default',
          total_files: 1,
          changed_files: 1,
          items: [
            {
              media_file_id: '100',
              current_relative_path: 'old.mkv',
              proposed_relative_path: 'new.mkv',
              changed: true,
            },
          ],
        },
      ],
    });
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.useRealTimers();
  });

  it('BulkOrganizeTab treats cancelled job.failed SSE event as neutral cancellation with partial report', async () => {
    getJob.mockResolvedValue({
      id: '77',
      state: 'cancelled',
      result: {
        total_targets: 10,
        processed_targets: 3,
        renamed_targets: 2,
        renamed_files: 4,
        skipped_files: 0,
        failed_targets: 0,
        cancelled: true,
        failures: [],
      },
    });
    const wrapper = mount(BulkOrganizeTab, {
      props: { libraries: [], isReadOnlyEffective: false },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    for (const h of sseHandlers['job.failed'] ?? []) {
      h({ kind: 'organize_apply_bulk', job_id: '77', error: 'Job cancelled' });
    }
    await flushPromises();

    const feedbacks = (wrapper.emitted('feedback') ?? []).map((a) => String(a[0]));
    expect(feedbacks.some((m) => m.includes('cancelled after 3 of 10') && m.includes('4 file(s)'))).toBe(true);
    const errors = (wrapper.emitted('error') ?? []).map((a) => String(a[0])).filter(Boolean);
    expect(errors).toEqual([]);
  });

  it('BulkOrganizeTab disables Rename All during search debounce', async () => {
    vi.useFakeTimers();
    const wrapper = mount(BulkOrganizeTab, {
      props: { libraries: [], isReadOnlyEffective: false },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const renameBtn = wrapper.findAll('button').find((b) => b.text().includes('Rename All'));
    expect(renameBtn?.attributes('disabled')).toBeUndefined();

    const searchInput = wrapper.find('input[aria-label="Filter organize titles"]');
    await searchInput.setValue('dune');
    expect(renameBtn?.attributes('disabled')).toBeDefined();

    vi.advanceTimersByTime(260);
    await flushPromises();
    expect(renameBtn?.attributes('disabled')).toBeUndefined();
  });

  it('MediaManagementSettingsView hides Bulk Organize without library.manage and handles listLibraries 403', async () => {
    setAuth(['system.settings'], false);
    listLibraries.mockRejectedValue(new Error('Forbidden'));

    const wrapper = mount(MediaManagementSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    expect(wrapper.text()).not.toContain('Bulk Organize');
    expect(wrapper.text()).toContain('Naming & Folders');
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });

  it('MediaManagementSettingsView does not mount BulkOrganizeTab on load error', async () => {
    setAuth(['system.settings', 'library.manage'], false);
    getMediaManagementConfig.mockRejectedValue(new Error('Boom'));

    const wrapper = mount(MediaManagementSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    expect(previewOrganizeBulk).not.toHaveBeenCalled();
    expect(wrapper.find('[role="alert"]').exists()).toBe(true);
  });

  it('MediaManagementSettingsView calls refreshReadOnlyMode even if putAutomationSettings fails', async () => {
    const auth = setAuth(['system.settings', 'library.manage'], false);
    const refreshSpy = vi.spyOn(auth, 'refreshReadOnlyMode').mockResolvedValue(undefined);
    putAutomationSettings.mockRejectedValue(new Error('automation down'));

    const wrapper = mount(MediaManagementSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().includes('Importing & Safety'))!.trigger('click');
    await flushPromises();

    const warnCheckbox = wrapper.findAll('input[type="checkbox"]').find((el) =>
      el.element.closest('label')?.textContent?.includes('Warn'),
    );
    expect(warnCheckbox).toBeDefined();
    await warnCheckbox!.setValue(false);
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(putMediaManagementConfig).toHaveBeenCalledTimes(1);
    expect(putAutomationSettings).toHaveBeenCalledTimes(1);
    expect(refreshSpy).toHaveBeenCalledTimes(1);
  });

  it('ImportExclusionsTab hides Add/Remove buttons without library.manage', async () => {
    setAuth(['system.settings'], false);
    const wrapper = mount(ImportExclusionsTab, {
      props: {
        exclusions: [
          {
            id: '9',
            media_type: 'movie',
            tmdb_id: 438631,
            tvdb_id: null,
            title: 'Dune',
            year: 2021,
            created_at: '2026-01-01T00:00:00Z',
          },
        ] as never,
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    expect(wrapper.text()).not.toContain('Add Exclusion');
    expect(wrapper.find('button[aria-label="Remove exclusion for Dune"]').exists()).toBe(false);
  });
});

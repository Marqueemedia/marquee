/**
 * Vitest unit tests for Native Subtitles UI (`SubtitlesSettingsView`, `SubtitleManagerModal`,
 * `WantedView` Missing Subtitles tab, `MassEditModal` subtitle profile assignment, and
 * `IssuesTabPanel` 1-click "Fix Subtitles").
 */
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { i18n } from '@/i18n';
import IssuesTabPanel from '@/components/activity/IssuesTabPanel.vue';
import MassEditModal from '@/components/library/MassEditModal.vue';
import SubtitleManagerModal from '@/components/media/SubtitleManagerModal.vue';
import WantedView from '@/views/activity/WantedView.vue';
import SubtitlesSettingsView from '@/views/settings/SubtitlesSettingsView.vue';
import { useAuthStore } from '@/stores/auth';

const mockRunSweep = vi.fn().mockResolvedValue({ job_id: '101' });
const mockRunBackfill = vi.fn().mockResolvedValue({ job_id: '102' });
const mockSetTargetSubtitleAssignment = vi.fn().mockResolvedValue(null);
const mockBulkSetSubtitleAssignments = vi.fn().mockResolvedValue({ updated_count: 2 });
const mockSearchFileSubtitles = vi.fn().mockResolvedValue([
  {
    provider_type: 'opensubtitles',
    provider_sub_id: 'os-42',
    download_token: 'tok-42',
    language: 'en',
    format: 'srt',
    forced: false,
    hearing_impaired: false,
    release_name: 'Dune.2021.1080p.WEB-DL-GRP',
    score: 94,
    score_reasons: ['moviehash'],
    meets_threshold: true,
    moviehash_match: true,
    uploader: 'subber',
    download_count: 500,
  },
]);
const mockDownloadSubtitle = vi.fn().mockResolvedValue({
  id: 22,
  media_file_id: '55',
  language: 'en',
  format: 'srt',
  source: 'provider',
  forced: false,
  hearing_impaired: false,
  timing_synced: false,
  is_upgradeable: false,
  stream_index: null,
  relative_path: 'Dune.en.srt',
  provider_type: 'opensubtitles',
  provider_sub_id: 'os-42',
  match_score: 94,
  discovered_at: '2026-12-30T00:00:00Z',
});
const mockUploadSubtitle = vi.fn().mockResolvedValue({});
const mockSyncSubtitleTiming = vi.fn().mockResolvedValue({ job_id: '201' });
const mockBlocklistReplaceSubtitle = vi.fn().mockResolvedValue({ job_id: '202' });
const mockDeleteSubtitle = vi.fn().mockResolvedValue(undefined);
const mockGetWantedSubtitles = vi.fn().mockResolvedValue({
  items: [
    {
      media_file_id: '77',
      media_item_id: '10',
      version_target_id: '100',
      library_id: '1',
      media_type: 'series',
      title: 'Severance',
      season_number: 2,
      episode_number: 1,
      relative_path: 'Severance/Season 02/Severance.S02E01.mkv',
      missing_slots: [
        { language: 'en', forced: false, hearing_impaired: 'exclude', is_upgrade: false, min_score: 70 },
        { language: 'es', forced: true, hearing_impaired: 'allow', is_upgrade: false, min_score: 60 },
      ],
    },
  ],
  total: 1,
  page: 1,
  page_size: 25,
});
const mockSearchWantedSubtitles = vi.fn().mockResolvedValue({ job_ids: ['301'] });
const mockFixSubtitleIssue = vi.fn().mockResolvedValue({
  issue_id: 1,
  action: 'replace',
  media_file_id: '55',
  job_id: '401',
});
const mockBulkEditTargets = vi.fn().mockResolvedValue([]);
const mockListIssues = vi.fn();

vi.mock('@/composables/useSseEvent', () => ({
  useSseEvent: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([
    { id: '1', name: 'Movies', media_type: 'movie', root_folders: [] },
  ]),
}));

vi.mock('@/api/dashboard', () => ({
  getWantedMissing: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 25 }),
  getWantedCutoff: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 25 }),
}));

vi.mock('@/api/acquisition', () => ({
  automaticSearch: vi.fn(),
  bulkAutoSearch: vi.fn().mockResolvedValue({ job_id: '900', kind: 'target_search' }),
}));

vi.mock('@/api/mediaManagement', () => ({
  applyOrganizeBulk: vi.fn().mockResolvedValue({ job_id: '901' }),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([{ id: '1', name: '1080p HD' }]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/targets', () => ({
  bulkEditTargets: (...a: unknown[]) => mockBulkEditTargets(...a),
  deleteTarget: vi.fn(),
  listTargets: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50 }),
}));

vi.mock('@/api/issues', () => ({
  listIssues: (...a: unknown[]) => mockListIssues(...a),
  addIssueComment: vi.fn(),
  replaceIssueRelease: vi.fn(),
  resolveIssue: vi.fn(),
  setIssueWatch: vi.fn(),
}));

vi.mock('@/api/subtitles', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/subtitles')>();
  return {
    ...actual,
    listSubtitleProviders: vi.fn().mockResolvedValue([
      {
        id: 1,
        name: 'OpenSubs',
        provider_type: 'opensubtitles',
        enabled: true,
        priority: 10,
        base_url: 'https://api.opensubtitles.com/api/v1',
        username: null,
        has_api_key: true,
        has_password: false,
        allow_insecure_tls: false,
        consecutive_failures: 0,
        backoff_until: null,
        quota_remaining: 0,
        quota_reset_at: new Date(Date.now() + 3600_000).toISOString(),
        last_error: 'Daily quota exhausted',
        capabilities: {
          default_base_url: 'https://api.opensubtitles.com/api/v1',
          requires_api_key: true,
          supports_user_login: true,
          supports_movies: true,
          supports_tv: true,
          supports_anime: true,
          supports_moviehash: true,
          supports_forced: true,
          default_rps: 5,
          restricted_languages: [],
        },
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
      {
        id: 2,
        name: 'Jimaku',
        provider_type: 'jimaku',
        enabled: true,
        priority: 20,
        base_url: 'https://jimaku.cc/api',
        username: null,
        has_api_key: true,
        has_password: false,
        allow_insecure_tls: false,
        consecutive_failures: 0,
        backoff_until: null,
        quota_remaining: null,
        quota_reset_at: null,
        last_error: null,
        capabilities: {
          default_base_url: 'https://jimaku.cc/api',
          requires_api_key: true,
          supports_user_login: false,
          supports_movies: true,
          supports_tv: false,
          supports_anime: true,
          supports_moviehash: false,
          supports_forced: false,
          default_rps: 1,
          restricted_languages: ['ja'],
        },
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    ]),
    listSubtitleProfiles: vi.fn().mockResolvedValue([
      {
        id: 1,
        name: 'English Default',
        ignore_embedded_pgs: true,
        skip_hardcoded_subs: true,
        auto_sync_timing: true,
        strip_sdh_when_standard: false,
        upgrade_until_score: 100,
        upgrade_window_days: 30,
        hi_tag_style: 'sdh',
        mark_default_flag: false,
        utf8_bom: false,
        items: [
          {
            id: 1,
            language: 'en',
            forced: false,
            hearing_impaired: 'exclude',
            only_when_audio_mismatch: true,
            min_score: 70,
          },
        ],
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    ]),
    listSubtitleAssignments: vi.fn().mockResolvedValue([]),
    listSubtitleHistory: vi.fn().mockResolvedValue([]),
    listSubtitleBlocklist: vi.fn().mockResolvedValue([]),
    getFileSubtitles: vi.fn().mockResolvedValue({
      media_file_id: '55',
      media_item_id: '10',
      version_target_id: '100',
      relative_path: 'Dune (2021)/Dune.mkv',
      audio_languages: 'en',
      effective_profile: {
        disabled: false,
        source_scope: 'library',
        profile: {
          id: 1,
          name: 'English Default',
          ignore_embedded_pgs: true,
          skip_hardcoded_subs: true,
          auto_sync_timing: true,
          strip_sdh_when_standard: false,
          upgrade_until_score: 100,
          upgrade_window_days: 30,
          hi_tag_style: 'sdh',
          mark_default_flag: false,
          utf8_bom: false,
          items: [],
          created_at: '2026-12-30T00:00:00Z',
          updated_at: '2026-12-30T00:00:00Z',
        },
      },
      subtitles: [
        {
          id: 10,
          media_file_id: '55',
          language: 'en',
          format: 'srt',
          source: 'embedded',
          forced: false,
          hearing_impaired: false,
          timing_synced: false,
          is_upgradeable: false,
          stream_index: 2,
          relative_path: null,
          provider_type: null,
          provider_sub_id: null,
          match_score: null,
          discovered_at: '2026-12-30T00:00:00Z',
        },
        {
          id: 11,
          media_file_id: '55',
          language: 'es',
          format: 'srt',
          source: 'provider',
          forced: true,
          hearing_impaired: false,
          timing_synced: true,
          is_upgradeable: false,
          stream_index: null,
          relative_path: 'Dune.es.forced.srt',
          provider_type: 'opensubtitles',
          provider_sub_id: 'os-11',
          match_score: 88,
          discovered_at: '2026-12-30T00:00:00Z',
        },
      ],
    }),
    setTargetSubtitleAssignment: (...a: unknown[]) => mockSetTargetSubtitleAssignment(...a),
    bulkSetSubtitleAssignments: (...a: unknown[]) => mockBulkSetSubtitleAssignments(...a),
    searchFileSubtitles: (...a: unknown[]) => mockSearchFileSubtitles(...a),
    downloadSubtitle: (...a: unknown[]) => mockDownloadSubtitle(...a),
    uploadSubtitle: (...a: unknown[]) => mockUploadSubtitle(...a),
    syncSubtitleTiming: (...a: unknown[]) => mockSyncSubtitleTiming(...a),
    blocklistReplaceSubtitle: (...a: unknown[]) => mockBlocklistReplaceSubtitle(...a),
    deleteSubtitle: (...a: unknown[]) => mockDeleteSubtitle(...a),
    getWantedSubtitles: (...a: unknown[]) => mockGetWantedSubtitles(...a),
    searchWantedSubtitles: (...a: unknown[]) => mockSearchWantedSubtitles(...a),
    fixSubtitleIssue: (...a: unknown[]) => mockFixSubtitleIssue(...a),
    runSubtitleBacklogSweep: () => mockRunSweep(),
    runSubtitleInventoryBackfill: (libId?: string | null) => mockRunBackfill(libId),
  };
});

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/media/:id', component: { template: '<div />' } },
    ],
  });
}

function seedAdmin(): void {
  const auth = useAuthStore();
  auth.principal = {
    user_id: 'u1',
    username: 'admin',
    roles: ['Admin'],
    permissions: ['system.settings', 'library.view', 'library.manage', 'requests.manage', 'queue.manage'],
    read_only_mode: false,
  };
}

describe('SubtitlesSettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    mockRunSweep.mockClear();
    mockRunBackfill.mockClear();
  });

  it('renders providers with quota warning and Jimaku ja-only badge, profiles, and triggers jobs', async () => {
    const wrapper = mount(SubtitlesSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    expect(wrapper.findAll('[data-subtitle-provider-row]').length).toBe(2);
    expect(wrapper.find('[data-subtitle-quota-warning]').exists()).toBe(true);
    expect(wrapper.find('[data-subtitle-ja-badge]').text()).toContain('ja only');

    await wrapper.findAll('button').find((b) => b.text() === 'Profiles')!.trigger('click');
    await flushPromises();
    expect(wrapper.findAll('[data-subtitle-profile-row]').length).toBe(1);
    expect(wrapper.text()).toContain('English Default');
    expect(wrapper.text()).toContain('Skip Hardcoded');

    await wrapper.findAll('button').find((b) => b.text() === 'Libraries & Jobs')!.trigger('click');
    await flushPromises();
    await wrapper.find('[data-subtitle-sweep-btn]').trigger('click');
    await flushPromises();
    expect(mockRunSweep).toHaveBeenCalledTimes(1);

    await wrapper.find('[data-subtitle-backfill-btn]').trigger('click');
    await flushPromises();
    expect(mockRunBackfill).toHaveBeenCalledWith(null);
  });
});

describe('SubtitleManagerModal', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    vi.clearAllMocks();
  });

  it('renders embedded and external tracks, overrides profile, searches/downloads, syncs, blocklists, and rejects >2 MiB upload', async () => {
    const wrapper = mount(SubtitleManagerModal, {
      props: {
        open: true,
        mediaFileId: '55',
        mediaItemId: '10',
        versionTargetId: '100',
        fileLabel: 'Dune.mkv',
        canManage: true,
        readOnlyMode: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const trackRows = wrapper.findAll('[data-subtitle-track-row]');
    expect(trackRows.length).toBe(2);
    // Embedded row has no sync/blocklist/delete buttons; external row does.
    expect(trackRows[0]!.find('[data-subtitle-sync-btn]').exists()).toBe(false);
    expect(trackRows[1]!.find('[data-subtitle-sync-btn]').exists()).toBe(true);
    expect(trackRows[1]!.find('[data-subtitle-blocklist-btn]').exists()).toBe(true);
    expect(trackRows[1]!.find('[data-subtitle-delete-btn]').exists()).toBe(true);

    // Override target subtitle profile.
    await wrapper.find('[data-subtitle-target-profile]').setValue('1');
    await flushPromises();
    expect(mockSetTargetSubtitleAssignment).toHaveBeenCalledWith('100', {
      subtitle_profile_id: 1,
      disabled: false,
    });

    // Interactive search & download.
    await wrapper.find('[data-subtitle-search-btn]').trigger('click');
    await flushPromises();
    expect(mockSearchFileSubtitles).toHaveBeenCalledWith('55', { language: null, forced: false });
    expect(wrapper.findAll('[data-subtitle-candidate-row]').length).toBe(1);
    expect(wrapper.text()).toContain('Hash Match');

    await wrapper.find('[data-subtitle-download-btn]').trigger('click');
    await flushPromises();
    expect(mockDownloadSubtitle).toHaveBeenCalledWith(
      '55',
      expect.objectContaining({
        provider_type: 'opensubtitles',
        provider_sub_id: 'os-42',
        download_token: 'tok-42',
        moviehash_match: true,
      }),
    );

    // Sync timing & blocklist-replace.
    await wrapper.find('[data-subtitle-sync-btn]').trigger('click');
    await flushPromises();
    expect(mockSyncSubtitleTiming).toHaveBeenCalledWith(11);

    await wrapper.find('[data-subtitle-blocklist-btn]').trigger('click');
    await flushPromises();
    expect(mockBlocklistReplaceSubtitle).toHaveBeenCalledWith(11, { enqueue_search: true });

    // Reject > 2 MiB file client-side.
    const bigFile = new File([new Uint8Array(2 * 1024 * 1024 + 1)], 'huge.srt', {
      type: 'text/plain',
    });
    const input = wrapper.find('[data-subtitle-upload-input]');
    Object.defineProperty(input.element, 'files', { value: [bigFile], configurable: true });
    await input.trigger('change');
    await flushPromises();
    expect(wrapper.find('[data-subtitle-upload-error]').text()).toContain('2 MiB');
    expect(mockUploadSubtitle).not.toHaveBeenCalled();
  });
});

describe('WantedView Missing Subtitles tab', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    vi.clearAllMocks();
  });

  it('loads missing subtitles, renders slot badges, and queues bulk search', async () => {
    const wrapper = mount(WantedView, {
      global: { plugins: [i18n, makeRouter()], stubs: { Teleport: true } },
    });
    await flushPromises();

    const subTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Missing Subtitles'));
    expect(subTab).toBeTruthy();
    await subTab!.trigger('click');
    await flushPromises();

    expect(mockGetWantedSubtitles).toHaveBeenCalled();
    const rows = wrapper.findAll('[data-wanted-subtitle-row]');
    expect(rows.length).toBe(1);
    expect(rows[0]!.text()).toContain('en');
    expect(rows[0]!.text()).toContain('es(forced)');

    await rows[0]!.find('input[type="checkbox"]').setValue(true);
    await wrapper.find('[data-wanted-subtitles-bulk-btn]').trigger('click');
    await flushPromises();
    expect(mockSearchWantedSubtitles).toHaveBeenCalledWith(['77']);
  });
});

describe('MassEditModal subtitle profile assignment', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    vi.clearAllMocks();
  });

  it('applies subtitle-only bulk assignment without calling bulkEditTargets', async () => {
    const wrapper = mount(MassEditModal, {
      props: {
        open: true,
        targetIds: ['101', '102'],
        mediaType: 'movie',
        canGrab: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const select = wrapper.find('#mass-edit-subtitle-profile');
    expect(select.exists()).toBe(true);
    await select.setValue('1');
    await flushPromises();

    const applyBtn = wrapper.findAll('button').find((b) => b.text() === 'Apply Changes');
    expect(applyBtn).toBeTruthy();
    expect(applyBtn!.attributes('disabled')).toBeUndefined();
    await applyBtn!.trigger('click');
    await flushPromises();

    expect(mockBulkEditTargets).not.toHaveBeenCalled();
    expect(mockBulkSetSubtitleAssignments).toHaveBeenCalledWith({
      target_ids: ['101', '102'],
      subtitle_profile_id: 1,
      disabled: false,
    });
  });
});

describe('IssuesTabPanel Fix Subtitles action', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    seedAdmin();
    vi.clearAllMocks();
    mockListIssues.mockResolvedValue([
      {
        id: 1,
        media_item_id: '10',
        media_title: 'Inception',
        media_type: 'movie',
        media_year: 2010,
        poster_url: null,
        version_target_id: '100',
        target_label: '4K',
        season_number: null,
        episode_id: null,
        episode_number: null,
        media_file_id: '55',
        reported_by_user_id: 'u1',
        reported_by_username: 'alice',
        category: 'subtitle',
        status: 'open',
        remediation_kind: null,
        description: 'Subtitles out of sync',
        resolution_note: null,
        resolved_by_username: null,
        watcher_count: 1,
        is_watching: false,
        is_reporter: false,
        comments: [],
        created_at: '2026-12-30T00:00:00Z',
        updated_at: '2026-12-30T00:00:00Z',
        resolved_at: null,
      },
      {
        id: 2,
        media_item_id: '11',
        media_title: 'Tenet',
        media_type: 'movie',
        media_year: 2020,
        poster_url: null,
        version_target_id: '101',
        target_label: '1080p',
        season_number: null,
        episode_id: null,
        episode_number: null,
        media_file_id: '56',
        reported_by_user_id: 'u1',
        reported_by_username: 'bob',
        category: 'audio',
        status: 'open',
        remediation_kind: null,
        description: 'Audio low',
        resolution_note: null,
        resolved_by_username: null,
        watcher_count: 1,
        is_watching: false,
        is_reporter: false,
        comments: [],
        created_at: '2026-12-30T00:00:00Z',
        updated_at: '2026-12-30T00:00:00Z',
        resolved_at: null,
      },
      {
        id: 3,
        media_item_id: '12',
        media_title: 'Memento',
        media_type: 'movie',
        media_year: 2000,
        poster_url: null,
        version_target_id: '102',
        target_label: '1080p',
        season_number: null,
        episode_id: null,
        episode_number: null,
        media_file_id: '57',
        reported_by_user_id: 'u1',
        reported_by_username: 'carol',
        category: 'subtitle',
        status: 'resolved',
        remediation_kind: null,
        description: 'Fixed',
        resolution_note: 'Done',
        resolved_by_username: 'admin',
        watcher_count: 1,
        is_watching: false,
        is_reporter: false,
        comments: [],
        created_at: '2026-12-30T00:00:00Z',
        updated_at: '2026-12-30T00:00:00Z',
        resolved_at: '2026-12-30T01:00:00Z',
      },
    ]);
  });

  it('shows Fix Subtitles only on active subtitle issues and submits replace and sync actions', async () => {
    const wrapper = mount(IssuesTabPanel, {
      global: { plugins: [i18n, makeRouter()], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Only issue #1 (open + subtitle) should show the button.
    const fixBtns = wrapper.findAll('[data-fix-subtitles-btn]');
    expect(fixBtns.length).toBe(1);

    // Replace mode (default).
    await fixBtns[0]!.trigger('click');
    await flushPromises();
    await wrapper.find('[data-fix-subtitles-confirm]').trigger('click');
    await flushPromises();
    expect(mockFixSubtitleIssue).toHaveBeenCalledWith(1, {
      action: 'replace',
      blocklist_current: true,
      language: null,
    });

    // Re-sync mode.
    await fixBtns[0]!.trigger('click');
    await flushPromises();
    await wrapper.find('[data-fix-subtitles-mode-sync]').trigger('click');
    await wrapper.find('[data-fix-subtitles-confirm]').trigger('click');
    await flushPromises();
    expect(mockFixSubtitleIssue).toHaveBeenCalledWith(1, {
      action: 'sync',
      blocklist_current: false,
      language: null,
    });
  });
});

describe('Audit hardening UI regressions', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('SubtitleProfileModal preserves 0 for upgrade_window_days and upgrade_until_score', async () => {
    const { default: SubtitleProfileModal } = await import(
      '@/components/settings/SubtitleProfileModal.vue'
    );
    const wrapper = mount(SubtitleProfileModal, {
      props: {
        open: true,
        profile: {
          id: 5,
          name: 'Zero Config',
          ignore_embedded_pgs: true,
          skip_hardcoded_subs: true,
          auto_sync_timing: true,
          strip_sdh_when_standard: false,
          upgrade_until_score: 0,
          upgrade_window_days: 0,
          hi_tag_style: 'sdh',
          mark_default_flag: false,
          utf8_bom: false,
          items: [
            {
              id: 1,
              language: 'nb',
              forced: false,
              hearing_impaired: 'exclude',
              only_when_audio_mismatch: false,
              min_score: 0,
            },
          ],
          created_at: '2026-12-30T00:00:00Z',
          updated_at: '2026-12-30T00:00:00Z',
        },
        saving: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    await wrapper.findAll('button').find((b) => b.text() === 'Save Profile')!.trigger('click');
    const emitted = wrapper.emitted('save');
    expect(emitted).toBeTruthy();
    const payload = emitted![0]![0] as {
      upgrade_until_score: number;
      upgrade_window_days: number;
      items: Array<{ language: string; min_score: number }>;
    };
    expect(payload.upgrade_until_score).toBe(0);
    expect(payload.upgrade_window_days).toBe(0);
    expect(payload.items[0]!.language).toBe('nb');
    expect(payload.items[0]!.min_score).toBe(0);
  });

  it('SubtitleProfileModal defaults skip_hardcoded_subs to true and emits false when toggled', async () => {
    const { default: SubtitleProfileModal } = await import(
      '@/components/settings/SubtitleProfileModal.vue'
    );
    const wrapper = mount(SubtitleProfileModal, {
      props: {
        open: true,
        profile: null,
        saving: false,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    await wrapper.find('#sub-prof-name').setValue('Custom Profile');
    const skipCheckbox = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Skip hardcoded-sub releases'))!
      .find('input[type="checkbox"]');
    expect((skipCheckbox.element as HTMLInputElement).checked).toBe(true);

    await skipCheckbox.setValue(false);
    await wrapper.findAll('button').find((b) => b.text() === 'Save Profile')!.trigger('click');
    const emitted = wrapper.emitted('save');
    expect(emitted).toBeTruthy();
    const payload = emitted![0]![0] as { skip_hardcoded_subs: boolean };
    expect(payload.skip_hardcoded_subs).toBe(false);
  });

  it('SubtitlesSettingsView hides Unblock when user has system.settings without library.manage', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-settings-only',
      username: 'settingsadmin',
      roles: ['SettingsOnly'],
      permissions: ['system.settings'],
      read_only_mode: false,
    };
    const subsApi = await import('@/api/subtitles');
    vi.mocked(subsApi.listSubtitleBlocklist).mockResolvedValueOnce([
      {
        id: 7,
        media_file_id: '55',
        provider_type: 'opensubtitles',
        provider_sub_id: 'os-7',
        language: 'en',
        reason: 'Out of sync',
        created_at: '2026-12-30T00:00:00Z',
      },
    ]);
    const wrapper = mount(SubtitlesSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();
    await wrapper.findAll('button').find((b) => b.text() === 'History & Blocklist')!.trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-subtitle-unblock-btn]').exists()).toBe(false);
  });
});

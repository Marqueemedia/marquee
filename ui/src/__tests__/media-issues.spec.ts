import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import IssuesTabPanel from '@/components/activity/IssuesTabPanel.vue';
import MediaIssuesBanner from '@/components/media/MediaIssuesBanner.vue';
import ReportIssueModal from '@/components/media/ReportIssueModal.vue';
import type { MediaIssueResponse } from '@/api/issues';
import type { VersionTargetDetailResponse } from '@/api/targets';
import { useAuthStore } from '@/stores/auth';
import RequestsView from '@/views/activity/RequestsView.vue';

const sseHandlers = new Map<string, Array<(payload: unknown) => void>>();
vi.mock('@/composables/useSseEvent', () => ({
  useSseEvent: (name: string, handler: (payload: unknown) => void) => {
    const list = sseHandlers.get(name) ?? [];
    list.push(handler);
    sseHandlers.set(name, list);
  },
}));

const mockListIssues = vi.fn();
const mockGetIssueSummary = vi.fn();
const mockReportIssue = vi.fn();
const mockSetIssueWatch = vi.fn();
const mockAddIssueComment = vi.fn();
const mockReplaceIssueRelease = vi.fn();
const mockResolveIssue = vi.fn();
const mockListRequests = vi.fn();
const mockGetRequestsSummary = vi.fn();
const mockGetMyRequestQuota = vi.fn();

vi.mock('@/api/issues', () => ({
  listIssues: (...a: unknown[]) => mockListIssues(...a),
  getIssueSummary: (...a: unknown[]) => mockGetIssueSummary(...a),
  listActiveIssuesForMedia: vi.fn().mockResolvedValue([]),
  reportIssue: (...a: unknown[]) => mockReportIssue(...a),
  setIssueWatch: (...a: unknown[]) => mockSetIssueWatch(...a),
  addIssueComment: (...a: unknown[]) => mockAddIssueComment(...a),
  replaceIssueRelease: (...a: unknown[]) => mockReplaceIssueRelease(...a),
  resolveIssue: (...a: unknown[]) => mockResolveIssue(...a),
}));

vi.mock('@/api/requests', () => ({
  listRequests: (...a: unknown[]) => mockListRequests(...a),
  getRequestsSummary: (...a: unknown[]) => mockGetRequestsSummary(...a),
  getMyRequestQuota: (...a: unknown[]) => mockGetMyRequestQuota(...a),
  approveRequest: vi.fn(),
  declineRequest: vi.fn(),
  cancelOrDeleteRequest: vi.fn(),
  retryRequest: vi.fn(),
  updateRequest: vi.fn(),
  bulkRequestAction: vi.fn(),
  listRequestRequesters: vi.fn().mockResolvedValue([]),
  getRequestOptions: vi.fn(),
}));

function makeIssue(overrides: Partial<MediaIssueResponse> = {}): MediaIssueResponse {
  return {
    id: 1,
    media_item_id: '10',
    media_title: 'Inception',
    media_type: 'movie',
    media_year: 2010,
    poster_url: null,
    version_target_id: '100',
    target_label: '4K HDR',
    season_number: null,
    episode_id: null,
    episode_number: null,
    media_file_id: '50',
    reported_by_user_id: 'u-1',
    reported_by_username: 'alice',
    category: 'audio',
    status: 'open',
    remediation_kind: null,
    description: 'Audio drifts after 40m',
    resolution_note: null,
    resolved_by_username: null,
    watcher_count: 2,
    is_watching: false,
    is_reporter: false,
    comments: [],
    created_at: '2026-12-29T00:00:00Z',
    updated_at: '2026-12-29T00:00:00Z',
    resolved_at: null,
    ...overrides,
  };
}

function seedPermissions(permissions: string[]): void {
  const auth = useAuthStore();
  auth.principal = {
    user_id: 'u-admin',
    username: 'admin',
    roles: ['TestRole'],
    permissions,
    is_authenticated: true,
    read_only_mode: false,
    auth_method: 'session',
  } as unknown as typeof auth.principal;
}

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/requests', component: { template: '<div />' } },
      { path: '/media/:id', component: { template: '<div />' } },
      { path: '/discover', component: { template: '<div />' } },
    ],
  });
}

describe('Media Issues UI & Time-to-Couch SSE', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    sseHandlers.clear();
    mockGetIssueSummary.mockResolvedValue({ open: 2, remediating: 1, resolved: 0, dismissed: 0 });
    mockGetRequestsSummary.mockResolvedValue({
      pending: 1,
      approved: 0,
      processing: 1,
      partially_available: 0,
      available: 0,
      declined: 0,
      cancelled: 0,
      failed: 0,
      total: 1,
      my_total: 1,
    });
    mockGetMyRequestQuota.mockResolvedValue(null);
  });

  it('ReportIssueModal submits issue and displays coalesced watcher confirmation', async () => {
    mockReportIssue.mockResolvedValueOnce({
      issue: makeIssue(),
      coalesced: true,
    });

    const target = {
      summary: {
        id: '100',
        label: '1080p',
        best_resolution: '1080p',
        file_count: 1,
        available_episode_count: 0,
      },
    } as unknown as VersionTargetDetailResponse;

    const wrapper = mount(ReportIssueModal, {
      props: {
        open: true,
        mediaItemId: '10',
        mediaTitle: 'Inception',
        mediaType: 'movie',
        targets: [target],
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });

    await wrapper.find('#issue-description').setValue('Audio cuts out');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(mockReportIssue).toHaveBeenCalledWith({
      media_item_id: '10',
      version_target_id: '100',
      season_number: null,
      episode_id: null,
      category: 'audio',
      description: 'Audio cuts out',
    });
    expect(wrapper.text()).toContain('Added you to the existing issue report');
  });

  it('MediaIssuesBanner renders active status and emits toggleWatch', async () => {
    const issue = makeIssue({ status: 'remediating', is_watching: false });
    const wrapper = mount(MediaIssuesBanner, {
      props: { issues: [issue], busyIds: new Set<number>() },
      global: { plugins: [i18n] },
    });

    expect(wrapper.text()).toContain('Known audio issue');
    expect(wrapper.text()).toContain('replacement in progress');
    expect(wrapper.text()).toContain('2 users watching this issue');
    await wrapper.find('button').trigger('click');
    expect(wrapper.emitted('toggleWatch')).toEqual([[issue]]);
  });

  it('IssuesTabPanel gates Replace Release on library.delete + queue.manage and defaults recycle_immediately=false', async () => {
    const router = makeRouter();
    mockListIssues.mockResolvedValue([makeIssue()]);
    mockReplaceIssueRelease.mockResolvedValueOnce({
      issue: makeIssue({ status: 'remediating' }),
      blocklisted_title: 'Inception.2010.BAD',
      recycled_file: false,
      search_job_id: '77',
    });

    // Moderator missing library.delete + queue.manage cannot see Replace Release
    seedPermissions(['library.view', 'requests.manage']);
    const modWrapper = mount(IssuesTabPanel, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();
    expect(mockListIssues).toHaveBeenCalledWith({
      status: undefined,
      active_only: true,
      category: undefined,
      limit: 100,
    });
    expect(modWrapper.text()).not.toContain('Replace Release');
    expect(modWrapper.text()).toContain('Resolve');

    // Full operator sees Replace Release with recycle_immediately unchecked by default
    seedPermissions(['library.view', 'requests.manage', 'library.delete', 'queue.manage']);
    const adminWrapper = mount(IssuesTabPanel, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();
    const repBtn = adminWrapper.findAll('button').find((b) => b.text().includes('Replace Release'));
    expect(repBtn).toBeDefined();
    await repBtn!.trigger('click');
    await flushPromises();

    const startBtn = adminWrapper
      .findAll('button')
      .find((b) => b.text().includes('Start Replacement'));
    await startBtn!.trigger('click');
    await flushPromises();

    expect(mockReplaceIssueRelease).toHaveBeenCalledWith(1, {
      version_target_id: '100',
      recycle_immediately: false,
    });
  });

  it('RequestsView renders Issues badge and live sanitized Time-to-Couch progress pill', async () => {
    const router = makeRouter();
    seedPermissions(['library.view', 'requests.manage']);
    mockListRequests.mockResolvedValue({
      items: [
        {
          id: 'r-1',
          user_id: 'u-1',
          username: 'alice',
          media_type: 'movie',
          tmdb_id: 27205,
          title: 'Inception',
          year: 2010,
          poster_url: null,
          quality_profile_id: '1',
          quality_profile_name: '1080p',
          target_library_id: '1',
          media_item_id: '10',
          version_target_id: '100',
          status: 'processing',
          source: 'manual',
          monitor_future_seasons: false,
          note: null,
          reviewed_by: null,
          reviewed_by_username: null,
          reviewed_at: null,
          decline_reason: null,
          failure_reason: null,
          seasons: [],
          created_at: '2026-12-29T00:00:00Z',
          updated_at: '2026-12-29T00:00:00Z',
        },
      ],
      total: 1,
      page: 1,
      page_size: 25,
      has_more: false,
    });

    const wrapper = mount(RequestsView, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Issues');
    expect(wrapper.text()).toContain('3');

    for (const fn of sseHandlers.get('request.progress') ?? []) {
      fn({
        type: 'request_progress_updated',
        version_target_id: '100',
        episode_id: null,
        stage: 'downloading',
        progress_pct: 64.2,
        eta_secs: 185,
      });
    }
    await flushPromises();

    const pill = wrapper.find('[data-time-to-couch-pill]');
    expect(pill.exists()).toBe(true);
    expect(pill.text()).toContain('Downloading');
    expect(pill.text()).toContain('64%');
    expect(pill.text()).toContain('3m');
  });
});

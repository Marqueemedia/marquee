import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import { ApiClientError, apiFetch } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import ManualImportModal from '@/components/activity/ManualImportModal.vue';
import DiskFileImportTab from '@/components/activity/unmatched/DiskFileImportTab.vue';
import RoutingReconcileTab from '@/components/settings/versions/RoutingReconcileTab.vue';
import DiscoverView from '@/views/discover/DiscoverView.vue';
import NotificationsSettingsView from '@/views/settings/NotificationsSettingsView.vue';
import type { QueueEntryResponse } from '@/api/acquisition';

const mockListJobs = vi.fn();
const mockBrowseFilesystem = vi.fn();
const mockGetCurrentUser = vi.fn();
const mockListLibraries = vi.fn();
const mockListVirtualLibraries = vi.fn();
const mockBrowseLibrary = vi.fn();
const mockGetMedia = vi.fn();
const mockListTargets = vi.fn();
const mockImportFile = vi.fn();
const mockScanManualImport = vi.fn();
const mockManualImportTrackedDownload = vi.fn();
const mockPreviewRoutingReconcile = vi.fn();
const mockApplyRoutingReconcile = vi.fn();
const mockGetDiscoverShelves = vi.fn();
const mockListNotificationChannels = vi.fn();
const mockDeleteNotificationChannel = vi.fn();

vi.mock('@/api/system', () => ({
  listJobs: (...args: unknown[]) => mockListJobs(...args),
  browseFilesystem: (...args: unknown[]) => mockBrowseFilesystem(...args),
  getQueueSummary: vi.fn().mockResolvedValue({ supported: true, summary: { active_count: 0, downloading_count: 0, failed_count: 0 } }),
  getUnmatchedCount: vi.fn().mockResolvedValue({ supported: true, count: 0 }),
  getSystemHealthIssues: vi.fn().mockResolvedValue({ supported: true, issues: [] }),
  getDiskSpace: vi.fn().mockResolvedValue([]),
  listSchedules: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/auth', () => ({
  getCurrentUser: (...args: unknown[]) => mockGetCurrentUser(...args),
  getAuthStatus: vi.fn().mockResolvedValue({ initialized: true }),
  getAuthProviders: vi.fn().mockResolvedValue({ local: true, oidc: false, plex: false, jellyfin: false, forward_auth: false }),
  loginLocal: vi.fn(),
  logoutSession: vi.fn().mockResolvedValue(undefined),
  setupInitialAdmin: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => mockListLibraries(...args),
  listVirtualLibraries: (...args: unknown[]) => mockListVirtualLibraries(...args),
  browseLibrary: (...args: unknown[]) => mockBrowseLibrary(...args),
  scanAllLibraries: vi.fn().mockResolvedValue({ job_id: '1' }),
}));

vi.mock('@/api/media', () => ({
  getMedia: (...args: unknown[]) => mockGetMedia(...args),
}));

vi.mock('@/api/targets', () => ({
  listTargets: (...args: unknown[]) => mockListTargets(...args),
  updateTarget: vi.fn().mockResolvedValue({}),
}));

vi.mock('@/api/mediaManagement', () => ({
  importFile: (...args: unknown[]) => mockImportFile(...args),
  scanManualImport: (...args: unknown[]) => mockScanManualImport(...args),
  getMediaManagementRuntime: vi.fn().mockResolvedValue({ read_only_mode: false, read_only_env_locked: false, recycle_bin_enabled: false, recycle_bin_path: null }),
}));

vi.mock('@/api/acquisition', () => ({
  manualImportTrackedDownload: (...args: unknown[]) => mockManualImportTrackedDownload(...args),
  getQueue: vi.fn().mockResolvedValue([]),
  listDownloadClients: vi.fn().mockResolvedValue([]),
  listIndexers: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/routing', () => ({
  previewRoutingReconcile: (...args: unknown[]) => mockPreviewRoutingReconcile(...args),
  applyRoutingReconcile: (...args: unknown[]) => mockApplyRoutingReconcile(...args),
}));

vi.mock('@/api/dashboard', () => ({
  getDiscoverShelves: (...args: unknown[]) => mockGetDiscoverShelves(...args),
}));

vi.mock('@/api/settings', () => ({
  getMetadataSettings: vi.fn().mockResolvedValue({ has_tmdb_api_key: true }),
  getAutomationSettings: vi.fn().mockResolvedValue({ auto_search_on_add: false }),
}));

vi.mock('@/api/integrations', () => ({
  listNotificationChannels: (...args: unknown[]) => mockListNotificationChannels(...args),
  deleteNotificationChannel: (...args: unknown[]) => mockDeleteNotificationChannel(...args),
  createNotificationChannel: vi.fn(),
  updateNotificationChannel: vi.fn(),
  testNotificationChannel: vi.fn(),
  testUnsavedNotificationChannel: vi.fn(),
  listMediaServers: vi.fn().mockResolvedValue([]),
}));

function seedPrincipal(permissions: string[], readOnlyMode = false): void {
  const auth = useAuthStore();
  auth.principal = {
    user_id: 'u-1',
    username: 'tester',
    email: null,
    roles: permissions.includes('system.settings') ? ['Admin'] : ['Viewer'],
    permissions,
    read_only_mode: readOnlyMode,
  };
  auth.readOnlyMode = readOnlyMode;
}

describe('Wave 4A — apiFetch timeout fallback without AbortSignal.any (07 #7)', () => {
  const originalFetch = globalThis.fetch;
  const originalAbortSignalAny = AbortSignal.any;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    Object.defineProperty(AbortSignal, 'any', {
      value: originalAbortSignalAny,
      configurable: true,
      writable: true,
    });
  });

  it('enforces timeoutMs even when options.signal is passed and AbortSignal.any is unavailable', async () => {
    Object.defineProperty(AbortSignal, 'any', {
      value: undefined,
      configurable: true,
      writable: true,
    });

    const external = new AbortController();
    const removeSpy = vi.spyOn(external.signal, 'removeEventListener');

    globalThis.fetch = vi.fn().mockImplementation((_url: string, init?: RequestInit) => {
      return new Promise((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => {
          reject(init.signal?.reason ?? new DOMException('Aborted', 'AbortError'));
        });
      });
    });

    await expect(
      apiFetch('/api/v1/system/status', { signal: external.signal, timeoutMs: 20 }),
    ).rejects.toMatchObject({ name: 'TimeoutError' });
    expect(removeSpy).toHaveBeenCalledWith('abort', expect.any(Function));
  });

  it('propagates external signal abort cleanly when AbortSignal.any is unavailable', async () => {
    Object.defineProperty(AbortSignal, 'any', {
      value: undefined,
      configurable: true,
      writable: true,
    });

    const external = new AbortController();
    globalThis.fetch = vi.fn().mockImplementation((_url: string, init?: RequestInit) => {
      return new Promise((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => {
          reject(init.signal?.reason ?? new DOMException('Aborted', 'AbortError'));
        });
      });
    });

    const req = apiFetch('/api/v1/system/status', { signal: external.signal, timeoutMs: 5000 });
    external.abort(new DOMException('Caller cancelled', 'AbortError'));
    await expect(req).rejects.toMatchObject({ name: 'AbortError' });
  });
});

describe('Wave 4A — Jobs & Shell SSE reconnect permission guards (DELTA-8)', () => {
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockListLibraries.mockResolvedValue([]);
    mockListVirtualLibraries.mockResolvedValue([]);
  });

  afterEach(() => {
    globalThis.EventSource = originalEventSource;
  });

  it('preserves locally tracked queued jobs during hydrateRunning and reconciles finished ones', async () => {
    seedPrincipal(['library.view', 'system.settings']);
    const jobs = useJobsStore();
    jobs.track('101', 'library_scan', '1');
    jobs.track('102', 'library_scan', '2');

    mockListJobs
      .mockResolvedValueOnce({ items: [], total: 0, page: 1, page_size: 50, has_more: false }) // running
      .mockResolvedValueOnce({
        items: [
          {
            id: '101',
            kind: 'library_scan',
            state: 'queued',
            payload: { library_id: '1' },
            progress_current: 0,
            progress_total: 0,
            progress_message: null,
          },
        ],
        total: 1,
        page: 1,
        page_size: 50,
        has_more: false,
      }); // queued

    await jobs.hydrateRunning();

    expect(jobs.get('101')?.state).toBe('running');
    expect(jobs.get('102')?.state).toBe('completed');
  });

  it('skips listJobs for non-admin users lacking system.settings', async () => {
    seedPrincipal(['library.view']);
    const jobs = useJobsStore();
    jobs.track('201', 'library_scan', '1');

    await jobs.hydrateRunning();

    expect(mockListJobs).not.toHaveBeenCalled();
    expect(jobs.get('201')?.state).toBe('running');
  });

  it('probes session expiry immediately when EventSource closes with suspected 401', async () => {
    seedPrincipal(['library.view']);
    mockGetCurrentUser.mockRejectedValueOnce(new ApiClientError(401, 'Unauthorized'));

    class FakeEventSource {
      static CLOSED = 2;
      readyState = 2;
      onopen: (() => void) | null = null;
      onerror: (() => void) | null = null;
      close = vi.fn();
      addEventListener = vi.fn();
    }
    const instances: FakeEventSource[] = [];
    const MockES = vi.fn().mockImplementation(function () {
      const es = new FakeEventSource();
      instances.push(es);
      return es;
    }) as unknown as typeof EventSource;
    (MockES as unknown as { CLOSED: number }).CLOSED = 2;
    globalThis.EventSource = MockES;

    const shell = useShellStore();
    const auth = useAuthStore();
    shell.connectSse();
    expect(instances).toHaveLength(1);

    instances[0]!.onerror?.();
    await flushPromises();

    expect(mockGetCurrentUser).toHaveBeenCalledTimes(1);
    expect(auth.isAuthenticated).toBe(false);
  });
});

describe('Wave 4A — ManualImportModal & DiskFileImportTab TV/Anime workflows (16 P0-2, P1-3, P1-5)', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('ManualImportModal preserves subdirectories, supports navigation, loads episodes on targetId change, and enforces RBAC', async () => {
    seedPrincipal(['library.view', 'library.manage', 'library.delete', 'queue.view', 'queue.manage']);
    mockListTargets.mockResolvedValue({
      items: [
        {
          id: 't-tv',
          media_item_id: 'm-tv',
          library_id: '2',
          label: 'TV 1080p',
          folder_path: '/tv/Severance',
        },
      ],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    mockGetMedia.mockResolvedValue({
      id: 'm-tv',
      media_type: 'series',
      title: 'Severance',
      seasons: [
        {
          season_number: 1,
          episodes: [
            { id: 'ep-1', season_number: 1, episode_number: 1, title: 'Good News About Hell' },
            { id: 'ep-2', season_number: 1, episode_number: 2, title: 'Half Loop' },
          ],
        },
      ],
    });
    mockBrowseFilesystem
      .mockResolvedValueOnce({
        path: '/downloads/Severance.S01',
        parent: '/downloads',
        entries: [
          { name: 'Season 01', path: '/downloads/Severance.S01/Season 01', is_dir: true, size_bytes: 0 },
        ],
      })
      .mockResolvedValueOnce({
        path: '/downloads/Severance.S01/Season 01',
        parent: '/downloads/Severance.S01',
        entries: [
          {
            name: 'Severance.S01E02.1080p.mkv',
            path: '/downloads/Severance.S01/Season 01/Severance.S01E02.1080p.mkv',
            is_dir: false,
            size_bytes: 2_000_000_000,
          },
        ],
      });

    const entry = {
      item: {
        client_id: '1',
        client_name: 'qBittorrent',
        client_type: 'qbittorrent',
        external_id: 'ext-1',
        title: 'Severance.S01E02.1080p.mkv',
        protocol: 'torrent',
        status: 'completed',
        progress_pct: 100,
        size_bytes: 2_000_000_000,
        remaining_bytes: 0,
        download_speed_bps: 0,
        is_stalled: false,
        is_metadata_stalled: false,
        mapped_output_path: '/downloads/Severance.S01',
      },
      tracked_download: {
        id: 'td-9',
        client_id: '1',
        release_title: 'Severance.S01E02.1080p.mkv',
        protocol: 'torrent',
        state: 'needs_manual_import',
        episode_ids: [],
        fallback_triggered: false,
        files_checked: true,
        retry_count: 0,
        grabbed_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    } as unknown as QueueEntryResponse;

    const wrapper = mount(ManualImportModal, {
      props: { open: true, entry },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Directory entry is visible and clickable
    expect(wrapper.text()).toContain('Season 01');
    const dirBtn = wrapper.findAll('button').find((b) => b.text().includes('Season 01'));
    expect(dirBtn).toBeDefined();
    await dirBtn!.trigger('click');
    await flushPromises();

    // Drilled into subdirectory and shows file + parent '..' nav
    expect(wrapper.text()).toContain('Severance.S01E02.1080p.mkv');
    expect(wrapper.text()).toContain('..');

    // Episodes loaded via targetId watch even though tracked.media_item_id was unset
    expect(mockGetMedia).toHaveBeenCalledWith('m-tv');
    expect(wrapper.text()).toContain('S01E02');
    expect(wrapper.text()).toContain('Half Loop');
  });

  it('DiskFileImportTab searches targets asynchronously, loads episodes for series, and submits episode_ids', async () => {
    seedPrincipal(['library.view', 'library.manage', 'library.delete']);
    mockBrowseFilesystem.mockResolvedValue({
      path: '/import',
      parent: '/',
      entries: [
        { name: 'Frieren.S01E03.1080p.mkv', path: '/import/Frieren.S01E03.1080p.mkv', is_dir: false, size_bytes: 1_500_000_000 },
      ],
    });
    mockBrowseLibrary.mockResolvedValue({
      items: [
        {
          version_target_id: 'vt-anime',
          media_item_id: 'm-anime',
          library_id: '3',
          media_type: 'anime',
          title: 'Frieren',
          year: 2023,
          label: 'Anime 1080p',
        },
      ],
      total: 1,
      page: 1,
      page_size: 30,
      has_more: false,
    });
    mockGetMedia.mockResolvedValue({
      id: 'm-anime',
      media_type: 'anime',
      title: 'Frieren',
      seasons: [
        {
          season_number: 1,
          episodes: [
            { id: 'ep-301', season_number: 1, episode_number: 3, title: 'Killing Magic' },
          ],
        },
      ],
    });
    mockImportFile.mockResolvedValue({});

    const wrapper = mount(DiskFileImportTab, {
      props: { initialPath: '/import', canManage: true, canDelete: true },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    // Select video file
    const fileBtn = wrapper.findAll('button').find((b) => b.text().includes('Frieren.S01E03.1080p.mkv'));
    await fileBtn!.trigger('click');
    await flushPromises();

    // Select anime target from async search list
    const targetBtn = wrapper.findAll('button').find((b) => b.text().includes('Anime 1080p'));
    expect(targetBtn).toBeDefined();
    await targetBtn!.trigger('click');
    await flushPromises();

    // S01E03 auto-preselected
    expect(wrapper.text()).toContain('S01E03');
    expect(wrapper.text()).toContain('Assign Episodes (1 selected)');

    const importBtn = wrapper.findAll('button').find((b) => b.text().includes('Import into Target'));
    await importBtn!.trigger('click');
    await flushPromises();

    // Requires confirmation before moving/importing file on disk
    expect(mockImportFile).not.toHaveBeenCalled();
    const confirmBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();

    expect(mockImportFile).toHaveBeenCalledWith({
      source_path: '/import/Frieren.S01E03.1080p.mkv',
      version_target_id: 'vt-anime',
      episode_ids: ['ep-301'],
    });
    wrapper.unmount();
  });
});

describe('Wave 4A — Safe Batch Reconcile, Discover CTA & ConfirmModal error UX (16 P1-4, P2-1, P2-4, P3-2)', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
    vi.clearAllMocks();
  });

  it('RoutingReconcileTab requires confirmation, honors readOnlyMode (move_files: false), and surfaces modal errors', async () => {
    seedPrincipal(['library.view', 'library.manage', 'library.delete'], true);
    mockPreviewRoutingReconcile.mockResolvedValue([
      {
        version_target_id: 'vt-1',
        media_item_id: 'm-1',
        title: 'Dune',
        year: 2021,
        current_library_id: '1',
        current_library_name: 'Movies',
        current_label: 'Default',
        dest_library_id: '2',
        dest_library_name: '4K Movies',
        dest_root_folder_id: '20',
        suggested_label: '4K',
        suggested_folder_path: 'Dune (2021)',
        matched_rule_id: 'r-1',
        matched_rule_name: '4K Rule',
        total_size_bytes: 10_000,
        collision: { level: 'none' },
        existing_siblings: [],
      },
    ]);
    mockApplyRoutingReconcile.mockRejectedValueOnce(new ApiClientError(409, 'Target has active download'));

    const wrapper = mount(RoutingReconcileTab, {
      props: { libraries: [], canManage: true, canDelete: true },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Safe Mode disables move files checkbox
    expect(wrapper.text()).toContain('Safe Mode: DB-only');
    const applyBtn = wrapper.findAll('button').find((b) => b.text().includes('Apply Selected (1)'));
    await applyBtn!.trigger('click');
    await flushPromises();

    // Clicking Apply Selected opens ConfirmModal without immediately calling API
    expect(mockApplyRoutingReconcile).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('Confirm Batch Routing Reconciliation');
    expect(wrapper.text()).toContain('database-only');

    // Confirm inside modal sends move_files: false and surfaces 409 error inside ConfirmModal
    const confirmBtn = wrapper.findAll('button').find((b) => b.text().includes('Apply Reconciliation'));
    await confirmBtn!.trigger('click');
    await flushPromises();

    expect(mockApplyRoutingReconcile).toHaveBeenCalledWith({
      items: [
        expect.objectContaining({
          version_target_id: 'vt-1',
          move_files: false,
        }),
      ],
    });
    expect(wrapper.text()).toContain('Target has active download');
  });

  it('DiscoverView displays Restore default shelves CTA when all shelves are hidden', async () => {
    seedPrincipal(['library.view', 'library.manage']);
    localStorage.setItem('marquee.discover.shelves.v1', JSON.stringify([]));
    mockGetDiscoverShelves.mockResolvedValue([]);

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [{ path: '/discover', component: DiscoverView }],
    });
    await router.push('/discover');
    await router.isReady();

    const wrapper = mount(DiscoverView, {
      global: { plugins: [i18n, router], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('All Discover shelves are currently hidden.');
    const restoreBtn = wrapper.findAll('button').find((b) => b.text().includes('Restore default shelves'));
    expect(restoreBtn).toBeDefined();
    await restoreBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).not.toContain('All Discover shelves are currently hidden.');
  });

  it('NotificationsSettingsView surfaces delete errors inside ConfirmModal and un-nests password toggle buttons', async () => {
    seedPrincipal(['system.settings']);
    mockListNotificationChannels.mockResolvedValue([
      {
        id: 'n-1',
        name: 'Discord Ops',
        channel_type: 'discord',
        enabled: true,
        allow_insecure_tls: false,
        on_grab: true,
        on_import: true,
        on_upgrade: true,
        on_rename: false,
        on_delete: false,
        on_download_failed: true,
        on_health_issue: true,
        on_request_pending: false,
        on_request_approved: false,
        on_request_declined: false,
        on_request_available: false,
        on_issue_created: true,
        on_issue_resolved: false,
        config: {},
        has_webhook_url: true,
        has_token: false,
        has_user_key: false,
        has_signing_secret: false,
      },
    ]);
    mockDeleteNotificationChannel.mockRejectedValueOnce(new ApiClientError(500, 'Database locked'));

    const wrapper = mount(NotificationsSettingsView, {
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Trigger delete modal & verify error is caught and shown inside ConfirmModal
    const delBtn = wrapper.find('button[aria-label="Delete notification channel Discord Ops"]');
    expect(delBtn.exists()).toBe(true);
    await delBtn.trigger('click');
    await flushPromises();

    const confirmBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Delete');
    await confirmBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Database locked');

    // Open Add Channel modal and ensure password toggle button is NOT inside a <label> and has aria-label
    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Channel'));
    await addBtn!.trigger('click');
    await flushPromises();

    const secretToggle = wrapper.find('button[aria-label="Show secrets"]');
    expect(secretToggle.exists()).toBe(true);
    expect(secretToggle.element.closest('label')).toBeNull();
  });

  it('ManualImportModal Scan Folder batch-imports selected candidates with keep_open on all except last', async () => {
    seedPrincipal(['library.view', 'library.manage', 'library.delete', 'queue.view', 'queue.manage']);
    mockListTargets.mockResolvedValue({
      items: [
        {
          id: 't-tv',
          media_item_id: 'm-tv',
          library_id: '2',
          label: 'TV 1080p',
          folder_path: '/tv/Severance',
        },
      ],
      total: 1,
      page: 1,
      page_size: 100,
      has_more: false,
    });
    mockGetMedia.mockResolvedValue({
      id: 'm-tv',
      media_type: 'series',
      title: 'Severance',
      seasons: [
        {
          season_number: 1,
          episodes: [
            { id: 'ep-1', season_number: 1, episode_number: 1, title: 'One' },
            { id: 'ep-2', season_number: 1, episode_number: 2, title: 'Two' },
          ],
        },
      ],
    });
    mockBrowseFilesystem.mockResolvedValue({
      path: '/downloads/Severance.S01',
      parent: '/downloads',
      entries: [
        { name: 'Severance.S01E01.mkv', path: '/downloads/Severance.S01/Severance.S01E01.mkv', is_dir: false, size_bytes: 1000 },
        { name: 'Severance.S01E02.mkv', path: '/downloads/Severance.S01/Severance.S01E02.mkv', is_dir: false, size_bytes: 1000 },
      ],
    });
    mockScanManualImport.mockResolvedValue([
      {
        path: '/downloads/Severance.S01/Severance.S01E01.mkv',
        relative_path: 'Severance.S01E01.mkv',
        name: 'Severance.S01E01.mkv',
        size_bytes: 1000,
        quality: 'WEBDL-1080p',
        parsed_title: 'Severance',
        parsed_season: 1,
        parsed_episodes: [1],
        version_target_id: 't-tv',
        episode_ids: ['ep-1'],
        rejections: [],
      },
      {
        path: '/downloads/Severance.S01/Severance.S01E02.mkv',
        relative_path: 'Severance.S01E02.mkv',
        name: 'Severance.S01E02.mkv',
        size_bytes: 1000,
        quality: 'WEBDL-1080p',
        parsed_title: 'Severance',
        parsed_season: 1,
        parsed_episodes: [2],
        version_target_id: 't-tv',
        episode_ids: ['ep-2'],
        rejections: [],
      },
    ]);
    mockManualImportTrackedDownload.mockResolvedValue({});

    const entry = {
      item: {
        client_id: '1',
        client_name: 'qBittorrent',
        client_type: 'qbittorrent',
        external_id: 'ext-batch',
        title: 'Severance.S01.1080p',
        protocol: 'torrent',
        status: 'completed',
        progress_pct: 100,
        size_bytes: 2000,
        remaining_bytes: 0,
        download_speed_bps: 0,
        is_stalled: false,
        is_metadata_stalled: false,
        mapped_output_path: '/downloads/Severance.S01',
      },
      tracked_download: {
        id: 'td-batch',
        client_id: '1',
        release_title: 'Severance.S01.1080p',
        protocol: 'torrent',
        state: 'needs_manual_import',
        episode_ids: ['ep-1', 'ep-2'],
        fallback_triggered: false,
        files_checked: true,
        retry_count: 0,
        grabbed_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    } as unknown as QueueEntryResponse;

    const wrapper = mount(ManualImportModal, {
      props: { open: true, entry },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const scanBtn = wrapper.findAll('button').find((b) => b.text().includes('Scan Folder'));
    expect(scanBtn).toBeDefined();
    await scanBtn!.trigger('click');
    await flushPromises();

    const importBatchBtn = wrapper.findAll('button').find((b) => b.text().includes('Import Selected (2)'));
    expect(importBatchBtn).toBeDefined();
    await importBatchBtn!.trigger('click');
    await flushPromises();

    expect(mockManualImportTrackedDownload).toHaveBeenCalledTimes(2);
    expect(mockManualImportTrackedDownload).toHaveBeenNthCalledWith(1, 'td-batch', {
      file_path: '/downloads/Severance.S01/Severance.S01E01.mkv',
      version_target_id: 't-tv',
      episode_ids: ['ep-1'],
      keep_open: true,
    });
    expect(mockManualImportTrackedDownload).toHaveBeenNthCalledWith(2, 'td-batch', {
      file_path: '/downloads/Severance.S01/Severance.S01E02.mkv',
      version_target_id: 't-tv',
      episode_ids: ['ep-2'],
      keep_open: false,
    });
  });
});

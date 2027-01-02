import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import ActivityMonitorsSettingsView from '@/views/settings/ActivityMonitorsSettingsView.vue';
import StreamingActivityView from '@/views/activity/StreamingActivityView.vue';
import SidebarMainNav from '@/components/shell/SidebarMainNav.vue';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import * as activityApi from '@/api/activity';

vi.mock('@/api/activity', () => ({
  listActivityMonitors: vi.fn(),
  createActivityMonitor: vi.fn(),
  updateActivityMonitor: vi.fn(),
  deleteActivityMonitor: vi.fn(),
  testActivityMonitor: vi.fn(),
  testUnsavedActivityMonitor: vi.fn(),
  getActivityStatus: vi.fn(),
  getActivityStreams: vi.fn(),
  terminateActivityStream: vi.fn(),
  getActivityHistory: vi.fn(),
  getActivityStats: vi.fn(),
  getActivityUsers: vi.fn(),
  getActivityViolations: vi.fn(),
  activityMonitorArtworkUrl: (id: string, p: string) => `/api/v1/activity/monitors/${id}/artwork?path=${encodeURIComponent(p)}`,
}));

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/streaming', component: { template: '<div />' } },
      { path: '/settings/activity-monitors', component: { template: '<div />' } },
    ],
  });
}

describe('ActivityMonitorsSettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('lists monitors, runs test, deletes monitor, and refreshes shell status', async () => {
    vi.mocked(activityApi.listActivityMonitors).mockResolvedValue([
      {
        id: '1',
        name: 'Home Tracearr',
        monitor_type: 'tracearr',
        capabilities: {
          supports_terminate_stream: true,
          supports_violations: true,
          supports_trust_scores: true,
          supports_multi_server: true,
          supports_activity_trends: true,
          supports_top_media: true,
          supports_artwork_proxy: true,
          default_port: 3000,
        },
        base_url: 'http://tracearr:3000',
        has_api_token: true,
        allow_insecure_tls: false,
        enabled: true,
        server_name: 'Plex Main',
        server_version: '3.5.0',
        last_status: 'ok',
        last_error: null,
        last_checked_at: new Date().toISOString(),
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    ]);
    vi.mocked(activityApi.testActivityMonitor).mockResolvedValue({
      server_name: 'Plex Main',
      server_version: '3.5.0',
      servers: [],
    });
    vi.mocked(activityApi.deleteActivityMonitor).mockResolvedValue(undefined);
    vi.mocked(activityApi.getActivityStatus).mockResolvedValue({
      enabled: true,
      monitor_count: 1,
      monitors: [],
    });

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-admin',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.settings', 'queue.view', 'queue.manage'],
      read_only_mode: false,
    };

    const wrapper = mount(ActivityMonitorsSettingsView, {
      global: {
        plugins: [i18n],
        stubs: {
          ConfirmModal: {
            props: ['open'],
            emits: ['confirm', 'close'],
            template:
              '<div v-if="open"><button data-test="confirm-del" @click="$emit(\'confirm\')">Remove</button></div>',
          },
        },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Home Tracearr');
    expect(wrapper.text()).toContain('Violations');

    const testBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Test');
    expect(testBtn).toBeDefined();
    await testBtn!.trigger('click');
    await flushPromises();
    expect(activityApi.testActivityMonitor).toHaveBeenCalledWith('1');
    expect(activityApi.getActivityStatus).toHaveBeenCalled();

    await wrapper.find('button[aria-label="Delete Home Tracearr"]').trigger('click');
    await wrapper.find('[data-test="confirm-del"]').trigger('click');
    await flushPromises();
    expect(activityApi.deleteActivityMonitor).toHaveBeenCalledWith('1');
  });
});

describe('StreamingActivityView & context-aware sidebar', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
  });

  it('hides Streaming nav item when disabled and shows it when enabled', () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-op',
      username: 'op',
      email: null,
      roles: ['Moderator'],
      permissions: ['library.view', 'queue.view'],
      read_only_mode: false,
    };
    const shell = useShellStore();
    shell.activityMonitorEnabled = false;

    const wOff = mount(SidebarMainNav, {
      props: { mode: 'desktop', isCollapsed: false, isActive: () => false },
      global: { plugins: [i18n], stubs: { UiTooltip: { template: '<slot />' } } },
    });
    expect(wOff.text()).not.toContain('Streaming');

    shell.activityMonitorEnabled = true;
    const wOn = mount(SidebarMainNav, {
      props: { mode: 'desktop', isCollapsed: false, isActive: () => false },
      global: { plugins: [i18n], stubs: { UiTooltip: { template: '<slot />' } } },
    });
    expect(wOn.text()).toContain('Streaming');
  });

  it('renders live streams, gates Stop Stream on queue.manage, and terminates stream', async () => {
    const router = makeRouter();
    await router.push('/streaming');
    await router.isReady();

    vi.mocked(activityApi.getActivityStatus).mockResolvedValue({
      enabled: true,
      monitor_count: 1,
      monitors: [
        {
          id: '1',
          name: 'Home Tracearr',
          monitor_type: 'tracearr',
          capabilities: {
            supports_terminate_stream: true,
            supports_violations: true,
            supports_trust_scores: true,
            supports_multi_server: true,
            supports_activity_trends: true,
            supports_top_media: true,
            supports_artwork_proxy: true,
            default_port: 3000,
          },
          server_name: 'Plex Main',
          last_status: 'ok',
        },
      ],
    });
    vi.mocked(activityApi.getActivityStreams).mockResolvedValue({
      summary: {
        total: 1,
        direct_play: 0,
        direct_stream: 0,
        transcode: 1,
        total_bandwidth_kbps: 8500,
        lan_bandwidth_kbps: 0,
        wan_bandwidth_kbps: 0,
      },
      streams: [
        {
          monitor_id: '1',
          monitor_name: 'Home Tracearr',
          monitor_type: 'tracearr',
          stream_id: 'st-42',
          username: 'alice',
          title: 'Dune',
          full_title: 'Dune',
          media_type: 'movie',
          state: 'playing',
          progress_percent: 50,
          is_transcode: true,
          transcode_decision: 'transcode',
          bitrate_kbps: 8500,
          resolution: '1080p',
          player: 'Shield TV',
          ip_address: null,
        },
      ],
      servers: [],
      errors: [],
    });
    vi.mocked(activityApi.terminateActivityStream).mockResolvedValue({
      success: true,
      message: 'Stopped stream',
      termination_log_id: 't1',
    });

    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-user',
      username: 'member',
      email: null,
      roles: ['User'],
      permissions: ['library.view', 'queue.view'],
      read_only_mode: false,
    };

    const viewOnly = mount(StreamingActivityView, {
      global: { plugins: [i18n, router] },
    });
    await flushPromises();
    expect(viewOnly.text()).toContain('Dune');
    expect(viewOnly.text()).toContain('8.5 Mbps');
    expect(viewOnly.text()).not.toContain('Stop Stream');
    expect(viewOnly.text()).not.toContain('Violations');

    auth.principal = {
      user_id: 'u-admin',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['library.view', 'queue.view', 'queue.manage', 'system.settings'],
      read_only_mode: false,
    };
    const adminView = mount(StreamingActivityView, {
      global: {
        plugins: [i18n, router],
        stubs: {
          ArchitecturalModal: {
            props: ['open'],
            template: '<div v-if="open"><slot /><slot name="footer" /></div>',
          },
        },
      },
    });
    await flushPromises();
    expect(adminView.text()).toContain('Stop Stream');
    expect(adminView.text()).toContain('Violations');

    const stopBtn = adminView.findAll('button').find((b) => b.text().includes('Stop Stream'));
    await stopBtn!.trigger('click');
    await flushPromises();
    const confirmStop = adminView
      .findAll('button')
      .filter((b) => b.text().includes('Stop Stream'))
      .pop();
    await confirmStop!.trigger('click');
    await flushPromises();

    expect(activityApi.terminateActivityStream).toHaveBeenCalledWith({
      monitor_id: '1',
      stream_id: 'st-42',
      reason: null,
    });
  });

  it('rejects external artwork URLs in activityMonitorArtworkUrl and resets stale filters', async () => {
    const actual = await vi.importActual<typeof import('@/api/activity')>('@/api/activity');
    expect(actual.activityMonitorArtworkUrl('1', 'https://cdn.example.com/poster.jpg')).toBeNull();
    expect(actual.activityMonitorArtworkUrl('1', '//evil.example.com/poster.jpg')).toBeNull();
    expect(actual.activityMonitorArtworkUrl('1', '/api/v1/images/p.jpg')).toContain(
      '/api/v1/activity/monitors/1/artwork?path=%2Fapi%2Fv1%2Fimages%2Fp.jpg',
    );

    const router = makeRouter();
    await router.push('/streaming');
    await router.isReady();

    let resolveStatus!: (v: activityApi.ActivityStatusResponse) => void;
    vi.mocked(activityApi.getActivityStatus).mockImplementation(
      () => new Promise((r) => (resolveStatus = r)),
    );
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-admin',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['library.view', 'queue.view', 'queue.manage', 'system.settings'],
      read_only_mode: false,
    };
    const w = mount(StreamingActivityView, { global: { plugins: [i18n, router] } });
    // Shows loading state instead of flashing "No activity monitor connected"
    expect(w.text()).toContain('Checking connected activity monitors');
    expect(w.text()).not.toContain('No activity monitor connected');
    resolveStatus({ enabled: false, monitor_count: 0, monitors: [] });
    await flushPromises();
    expect(w.text()).toContain('No activity monitor connected');
  });
});

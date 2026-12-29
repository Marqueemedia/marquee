import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import MediaServersSettingsView from '@/views/settings/MediaServersSettingsView.vue';
import NotificationChannelModal from '@/components/settings/NotificationChannelModal.vue';
import SmtpSettingsCard from '@/components/settings/SmtpSettingsCard.vue';
import NotificationsSettingsView from '@/views/settings/NotificationsSettingsView.vue';
import IntegrationsSettingsView from '@/views/settings/IntegrationsSettingsView.vue';
import MetadataSettingsView from '@/views/settings/MetadataSettingsView.vue';
import TvdbConfigModal from '@/components/settings/metadata/TvdbConfigModal.vue';
import GeneralSettingsView from '@/views/settings/GeneralSettingsView.vue';
import AuthSettingsView from '@/views/settings/AuthSettingsView.vue';
import UsersAccessSettingsView from '@/views/settings/UsersAccessSettingsView.vue';
import SystemSettingsView from '@/views/settings/SystemSettingsView.vue';
import SystemBackupsTab from '@/components/settings/system/SystemBackupsTab.vue';
import * as integrationsApi from '@/api/integrations';
import * as securityApi from '@/api/security';
import * as systemApi from '@/api/system';
import { formatAuditEvent } from '@/lib/auditFormat';
import { useAuthStore } from '@/stores/auth';

vi.mock('@/api/integrations', () => ({
  listMediaServers: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'Living Room Plex',
      server_type: 'plex',
      base_url: 'http://plex:32400',
      enabled: true,
      has_api_token: true,
      allow_insecure_tls: false,
      notify_on_import: true,
      notify_on_upgrade: true,
      notify_on_rename: true,
      notify_on_delete: true,
      path_mappings: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listNotificationChannels: vi.fn().mockResolvedValue([
    {
      id: '1',
      name: 'Homelab Discord',
      channel_type: 'discord',
      enabled: true,
      allow_insecure_tls: false,
      config: {},
      has_webhook_url: true,
      has_token: false,
      has_user_key: false,
      has_signing_secret: false,
      has_apprise_urls: false,
      has_apprise_config_key: false,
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
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  createMediaServer: vi.fn().mockImplementation((b) => Promise.resolve({ id: '9', ...b })),
  updateMediaServer: vi.fn(),
  deleteMediaServer: vi.fn(),
  testMediaServer: vi.fn(),
  testUnsavedMediaServer: vi.fn(),
  startPlexPin: vi.fn(),
  pollPlexPin: vi.fn(),
  refreshMediaServer: vi.fn(),
  refreshAllMediaServers: vi.fn(),
  createNotificationChannel: vi.fn().mockImplementation((b) => Promise.resolve({ id: '9', ...b })),
  updateNotificationChannel: vi.fn(),
  deleteNotificationChannel: vi.fn(),
  testNotificationChannel: vi.fn(),
  testUnsavedNotificationChannel: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/settings', () => ({
  getGeneralSettings: vi.fn().mockResolvedValue({
    instance_name: 'Marquee',
    public_url: 'https://marquee.lab',
    trusted_proxies: [],
    frame_ancestors: "'self'",
    timezone: 'UTC',
    language: 'en',
    log_level: 'info',
    analytics_enabled: false,
  }),
  putGeneralSettings: vi.fn().mockImplementation((b) => Promise.resolve(b)),
  getEmailSettings: vi.fn().mockResolvedValue({
    enabled: false,
    host: '',
    port: 587,
    encryption: 'start_tls',
    from_address: '',
    from_name: 'Marquee',
    reply_to: null,
    allow_insecure_tls: false,
    has_username: false,
    has_password: false,
    public_url_configured: true,
    is_configured: false,
  }),
  putEmailSettings: vi.fn().mockImplementation((b) =>
    Promise.resolve({
      ...b,
      has_username: Boolean(b.username),
      has_password: Boolean(b.password),
      public_url_configured: true,
      is_configured: Boolean(b.enabled && b.host && b.from_address),
    }),
  ),
  testEmailSettings: vi.fn().mockResolvedValue({
    ok: true,
    latency_ms: 42,
    message: 'Test email sent',
  }),
  getProxyDiagnostics: vi.fn().mockResolvedValue({
    observed_peer_ip: '172.18.0.5',
    effective_client_ip: '172.18.0.5',
    effective_origin: 'http://marquee.lab',
    is_https: false,
    matched_trusted_proxy: false,
    active_public_url: 'https://marquee.lab',
    active_trusted_proxies: [],
    active_base_path: '',
    mounted_base_path: '',
    active_frame_ancestors: "'self'",
    observed_headers: {
      host: 'marquee.lab',
      x_forwarded_for: '203.0.113.42',
      x_forwarded_proto: 'https',
      x_forwarded_host: 'marquee.lab',
      cf_connecting_ip: null,
    },
    detected_forward_auth_headers: {},
    oidc_callback_url: 'https://marquee.lab/auth/oidc/callback',
    plex_callback_url: 'https://marquee.lab/login',
    suggestions: ['X-Forwarded-* headers were received, but the TCP peer IP is not in Trusted Proxies.'],
  }),
  getAutomationSettings: vi.fn().mockResolvedValue({
    rss_sync_interval_minutes: 15,
    missing_upgrade_sweep_interval_minutes: 60,
    cdh_interval_seconds: 60,
    max_concurrent_downloads: 5,
    auto_search_on_add: true,
    auto_blocklist_on_failure: true,
    bad_groups_enabled: true,
    seadex_enabled: true,
    seadex_best_bonus: 2000,
    seadex_preferred_bonus: 1000,
    cross_seed_webhook_url: null,
    cross_seed_allow_insecure_tls: false,
    has_cross_seed_api_key: false,
  }),
  putAutomationSettings: vi.fn().mockImplementation((b) => Promise.resolve(b)),
  getMetadataSettings: vi.fn().mockResolvedValue({
    use_marquee_relay: true,
    relay_available: true,
    tmdb_mode: 'api_key',
    tvdb_mode: 'relay',
    has_tmdb_api_key: true,
    tmdb_base_url: '',
    has_tvdb_api_key: false,
    has_tvdb_pin: false,
    tvdb_base_url: '',
    language: 'en-US',
    region: 'US',
    prefer_english_titles: true,
    include_adult: false,
    default_episode_ordering: 'tvdb_aired',
    anime_mapping_sync_enabled: true,
    imdb_ratings_sync_enabled: false,
    tvmaze_enabled: true,
  }),
  putMetadataSettings: vi.fn(),
  testTmdb: vi.fn(),
  testTvdb: vi.fn(),
  testTvMaze: vi.fn(),
  syncAnimeMappings: vi.fn(),
  syncImdbRatings: vi.fn().mockResolvedValue({ job_id: '42', kind: 'imdb_ratings_sync', deduplicated: false }),
  getAuthSettings: vi.fn().mockResolvedValue({
    local_auth_enabled: true,
    session_lifetime_days: 14,
    has_oidc_client_secret: false,
    trusted_proxies_configured: false,
    oidc: { enabled: false, group_claim: 'groups', group_role_map: {} },
    plex: { enabled: false },
    jellyfin: { enabled: false, server_url: 'http://jellyfin:8096', server_type: 'jellyfin' },
    forward_auth: {
      enabled: false,
      preset: 'authelia',
      user_header: 'Remote-User',
      email_header: 'Remote-Email',
      groups_header: 'Remote-Groups',
      group_delimiter: ',',
      group_role_map: {},
    },
  }),
  putAuthSettings: vi.fn().mockImplementation((b) =>
    Promise.resolve({
      local_auth_enabled: b.local_auth_enabled ?? true,
      session_lifetime_days: b.session_lifetime_days ?? 14,
      has_oidc_client_secret: false,
      trusted_proxies_configured: false,
      oidc: b.oidc ?? { enabled: false },
      plex: b.plex ?? { enabled: false },
      jellyfin: b.jellyfin ?? { enabled: false },
      forward_auth: b.forward_auth ?? { enabled: false },
    }),
  ),
  testOidcDiscovery: vi.fn().mockResolvedValue({
    issuer: 'https://auth.example.com',
    authorization_endpoint: 'https://auth.example.com/authorize',
    token_endpoint: 'https://auth.example.com/token',
    userinfo_endpoint: null,
  }),
  testJellyfinAuth: vi.fn().mockResolvedValue({
    server_name: 'Home Jellyfin',
    version: '10.10.0',
    product_name: 'Jellyfin Server',
  }),
  listPlexAuthUsers: vi.fn().mockResolvedValue({ server_users: [], linked_users: [], marquee_users: [] }),
  listJellyfinAuthUsers: vi.fn().mockResolvedValue({ server_users: [], linked_users: [], marquee_users: [] }),
  grantExternalAuthUser: vi.fn(),
  revokeExternalAuthUser: vi.fn(),
}));

vi.mock('@/api/iam', () => ({
  listUsers: vi.fn().mockResolvedValue([
    {
      id: 'u1',
      username: 'admin',
      email: 'admin@example.com',
      disabled: false,
      has_local_password: true,
      roles: ['Admin'],
      permissions: ['system.users'],
      identities: [],
      overrides: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  listRoles: vi.fn().mockResolvedValue([
    {
      id: 'r1',
      name: 'Admin',
      description: 'Full access',
      is_system: true,
      permissions: ['system.users', 'system.settings'],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
    {
      id: 'r2',
      name: 'Viewer',
      description: 'Read-only access',
      is_system: true,
      permissions: ['library.view', 'calendar.view', 'queue.view'],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    },
  ]),
  createUser: vi.fn(),
  updateUser: vi.fn(),
  deleteUser: vi.fn(),
  setUserOverrides: vi.fn(),
  listUserSessionsAdmin: vi.fn().mockResolvedValue([]),
  revokeUserIdentityAdmin: vi.fn(),
  createRole: vi.fn(),
  updateRole: vi.fn(),
  deleteRole: vi.fn(),
}));

vi.mock('@/api/security', () => ({
  listApiKeys: vi.fn().mockResolvedValue([
    {
      id: 'k1',
      name: 'Jellyseerr',
      key_prefix: 'mq_live_ab',
      created_at: '2026-01-01T00:00:00Z',
      last_used_at: null,
    },
  ]),
  createApiKey: vi.fn(),
  updateApiKey: vi.fn(),
  deleteApiKey: vi.fn(),
  listSessions: vi.fn().mockResolvedValue([]),
  revokeSession: vi.fn(),
  revokeOtherSessions: vi.fn().mockResolvedValue({ revoked: 0 }),
  listAuditLogs: vi.fn().mockResolvedValue({ items: [], total: 0, page: 1, page_size: 50, has_more: false }),
}));

vi.mock('@/api/system', () => ({
  getSystemStatus: vi.fn().mockResolvedValue({
    version: '2.0.0-alpha.1',
    database_backend: 'sqlite',
    ffprobe_available: true,
    os: 'linux',
    arch: 'x86_64',
    secret_key_source: 'file',
    config_dir: '/config',
    started_at: '2026-01-01T00:00:00Z',
    uptime_seconds: 3600,
  }),
  healthSourceToSettingsRoute: vi.fn().mockReturnValue('/settings/system'),
  backupDownloadUrl: vi.fn((f: string) => `/api/v1/system/backups/${f}/download`),
  restoreBackupUpload: vi.fn(),
  getDiagnostics: vi.fn().mockResolvedValue({
    media_items: 120,
    version_targets: 140,
    media_files: 500,
    active_sessions: 2,
    jobs_queued: 0,
    jobs_running: 0,
    jobs_failed: 0,
    libraries: 3,
    download_clients: 1,
    indexers: 2,
    outbox_pending: 0,
    outbox_dead: 0,
    tracked_downloads: 1,
    database_backend: 'sqlite',
  }),
  getSystemHealth: vi.fn().mockResolvedValue([]),
  getDiskSpace: vi.fn().mockResolvedValue([]),
  listSchedules: vi.fn().mockResolvedValue([]),
  runSchedule: vi.fn(),
  listBackups: vi.fn().mockResolvedValue([]),
  createBackup: vi.fn().mockResolvedValue({ job_id: '77', kind: 'config_backup', deduplicated: false }),
  restoreBackup: vi.fn(),
  deleteBackup: vi.fn(),
  getStagedDbRestore: vi.fn().mockResolvedValue(null),
  stageDbRestore: vi.fn().mockResolvedValue({
    source_filename: 'marquee-db-20260101-120000-abc123.sqlite',
    staged_at: '2026-01-01T12:05:00Z',
  }),
  cancelStagedDbRestore: vi.fn().mockResolvedValue(undefined),
  listLogFiles: vi.fn().mockResolvedValue([]),
  tailLogs: vi.fn().mockResolvedValue({ lines: [], total_matched: 0 }),
}));

describe('Settings — Integrations, Access & System', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('renders MediaServersSettingsView and supports Silo target in MediaServerFormModal', async () => {
    const wrapper = mount(MediaServersSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Living Room Plex');

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Media Server'));
    expect(addBtn).toBeDefined();
    await addBtn!.trigger('click');
    await flushPromises();

    const typeSelect = wrapper.find('select');
    const options = typeSelect.findAll('option').map((o) => o.attributes('value'));
    expect(options).toEqual(['plex', 'jellyfin', 'emby', 'silo']);

    await typeSelect.setValue('silo');
    await flushPromises();
    expect(wrapper.text()).toContain('Admin API Key');
    expect(wrapper.text()).toContain(':8090');
    expect(wrapper.text()).not.toContain('PLEX ACCOUNT SIGN-IN');
    const urlInput = wrapper.find('input[type="url"]');
    expect(urlInput.attributes('placeholder')).toBe('http://silo:8090');
  });

  it('renders NotificationsSettingsView and drives NotificationChannelModal fields from descriptors', async () => {
    const wrapper = mount(NotificationsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Homelab Discord');

    const smtpTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('SMTP Email'));
    expect(smtpTab).toBeDefined();
    await smtpTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Outbound Email (SMTP)');

    const channelsTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Channels'));
    await channelsTab!.trigger('click');
    await flushPromises();

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Channel'));
    expect(addBtn).toBeDefined();
    await addBtn!.trigger('click');
    await flushPromises();

    const providerSelect = wrapper
      .findAll('select')
      .find((s) => s.find('option[value="ntfy"]').exists());
    expect(providerSelect).toBeDefined();
    await providerSelect!.setValue('ntfy');
    await flushPromises();
    expect(wrapper.text()).toContain('Basic Auth Username (optional)');
    expect(wrapper.text()).toContain('Priority (1–5, optional)');
    expect(wrapper.text()).toContain('HTTP Basic Auth password when Username is also set');

    await providerSelect!.setValue('telegram');
    await flushPromises();
    expect(wrapper.text()).toContain('Bot Token');
    expect(wrapper.text()).toContain('Chat ID');

    await providerSelect!.setValue('webhook');
    await flushPromises();
    expect(wrapper.text()).toContain('HMAC Signing Secret (optional)');

    await providerSelect!.setValue('email');
    await flushPromises();
    expect(wrapper.text()).toContain('Recipient Email Addresses');
    expect(wrapper.text()).toContain('On Request Pending');

    // Apprise descriptor fields & submission
    await providerSelect!.setValue('apprise');
    await flushPromises();
    expect(wrapper.text()).toContain('Apprise API Server URL');
    expect(wrapper.text()).toContain('Stateless Notification URLs (encrypted)');
    expect(wrapper.text()).toContain('Stateful Config Key (optional)');
    expect(wrapper.text()).toContain('Message Format');

    const nameInput = wrapper.find('input[required][type="text"]');
    await nameInput.setValue('Homelab Apprise');
    const urlInput = wrapper.find('input[type="url"]');
    await urlInput.setValue('http://apprise:8000');
    await wrapper.find('#notif-apprise-urls').setValue('slack://TokenA/TokenB');
    const saveBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Save');
    expect(saveBtn).toBeDefined();
    await saveBtn!.trigger('click');
    await flushPromises();
    expect(integrationsApi.createNotificationChannel).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'Homelab Apprise',
        channel_type: 'apprise',
        config: expect.objectContaining({
          url: 'http://apprise:8000',
          apprise_format: 'text',
        }),
        secrets: expect.objectContaining({
          apprise_urls: 'slack://TokenA/TokenB',
        }),
      }),
    );

    // Re-open modal as non-Admin -> Custom Script shows Admin-only warning & disables Save.
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-non-admin',
      username: 'operator',
      email: null,
      roles: ['SettingsDelegate'],
      permissions: ['system.settings'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    await addBtn!.trigger('click');
    await flushPromises();
    const select2 = wrapper
      .findAll('select')
      .find((s) => s.find('option[value="custom_script"]').exists());
    await select2!.setValue('custom_script');
    await flushPromises();
    expect(wrapper.text()).toContain('require an interactive Admin session');
    expect(wrapper.text()).toContain('MARQUEE_EVENT_TYPE');
    const blockedSave = wrapper.findAll('button').find((b) => b.text().trim() === 'Save');
    expect(blockedSave!.attributes('disabled')).toBeDefined();

    // Switch principal to Admin -> Custom Script submits script_path, script_args, timeout_secs.
    auth.principal = {
      ...auth.principal,
      roles: ['Admin'],
    };
    await flushPromises();
    expect(blockedSave!.attributes('disabled')).toBeUndefined();
    const scriptNameInput = wrapper.find('input[required][type="text"]');
    await scriptNameInput.setValue('Post-Import Hook');
    const scriptPathInput = wrapper.find('input[placeholder="/usr/local/bin/marquee-notify.sh"]');
    await scriptPathInput.setValue('/usr/local/bin/notify.sh');
    const argsTextarea = wrapper.find('textarea');
    await argsTextarea.setValue('--notify\n--quiet');
    const timeoutInput = wrapper.find('#notif-script-timeout');
    await timeoutInput.setValue('45');
    await blockedSave!.trigger('click');
    await flushPromises();
    expect(integrationsApi.createNotificationChannel).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'Post-Import Hook',
        channel_type: 'custom_script',
        config: expect.objectContaining({
          script_path: '/usr/local/bin/notify.sh',
          script_args: ['--notify', '--quiet'],
          timeout_secs: 45,
        }),
      }),
    );
  });

  it('allows clearing saved Apprise config_key or urls when editing a channel', async () => {
    vi.mocked(integrationsApi.updateNotificationChannel).mockResolvedValueOnce({
      id: '42',
      name: 'Stateful Apprise',
      channel_type: 'apprise',
      enabled: true,
      allow_insecure_tls: false,
      on_grab: false,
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
      config: { url: 'http://apprise:8000', apprise_format: 'text' },
      has_webhook_url: false,
      has_token: false,
      has_user_key: false,
      has_signing_secret: false,
      has_apprise_urls: true,
      has_apprise_config_key: false,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });

    const wrapper = mount(NotificationChannelModal, {
      props: {
        open: true,
        editing: {
          id: '42',
          name: 'Stateful Apprise',
          channel_type: 'apprise',
          enabled: true,
          allow_insecure_tls: false,
          on_grab: false,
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
          config: { url: 'http://apprise:8000', apprise_format: 'text', apprise_tags: 'ops' },
          has_webhook_url: false,
          has_token: false,
          has_user_key: false,
          has_signing_secret: false,
          has_apprise_urls: true,
          has_apprise_config_key: true,
          created_at: '2026-01-01T00:00:00Z',
          updated_at: '2026-01-01T00:00:00Z',
        },
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Clear saved stateful config key and supply stateless notification URLs instead.
    const clearKeyBox = wrapper.find('#notif-clear-apprise-config-key');
    expect(clearKeyBox.exists()).toBe(true);
    expect(wrapper.find('#notif-clear-apprise-urls').exists()).toBe(true);
    await clearKeyBox.setValue(true);
    await wrapper.find('#notif-apprise-urls').setValue('slack://TokenA/TokenB');
    expect(wrapper.find('#notif-apprise-config-key').attributes('disabled')).toBeDefined();

    const saveBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Save');
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(integrationsApi.updateNotificationChannel).toHaveBeenCalledWith(
      '42',
      expect.objectContaining({
        channel_type: 'apprise',
        secrets: expect.objectContaining({
          apprise_config_key: '',
          apprise_urls: 'slack://TokenA/TokenB',
        }),
      }),
    );
  });

  it('renders IntegrationsSettingsView with API Keys tab and *arr v3 endpoints', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: [
        'library.view',
        'library.manage',
        'library.delete',
        'queue.view',
        'queue.manage',
        'system.audit',
        'system.settings',
      ],
      read_only_mode: false,
    });
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: IntegrationsSettingsView },
        { path: '/settings/:pathMatch(.*)*', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();
    const wrapper = mount(IntegrationsSettingsView, { global: { plugins: [i18n, router] } });
    await flushPromises();
    expect(wrapper.text()).toContain('Jellyseerr');
    expect(wrapper.text()).toContain('mq_live_ab');
    expect(wrapper.text()).toContain('View *arr & API Endpoints');

    const arrTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('*arr v3 Shims'));
    expect(arrTab).toBeDefined();
    await arrTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('https://marquee.lab/radarr');
    expect(wrapper.text()).toContain('https://marquee.lab/sonarr');
  });

  it('renders MetadataSettingsView relay, TheTVDB and TMDB provider cards, and opens config modals', async () => {
    const wrapper = mount(MetadataSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Marquee Metadata Relay');
    expect(wrapper.text()).toContain('TheTVDB');
    expect(wrapper.text()).toContain('Primary · TV & Anime');
    expect(wrapper.text()).toContain('Marquee Relay');
    expect(wrapper.text()).toContain('TMDB');
    expect(wrapper.text()).toContain('Personal Key');
    expect(wrapper.text()).toContain('TVMaze');
    expect(wrapper.text()).toContain('Anime Mappings');
    expect(wrapper.text()).toContain('IMDb Ratings');

    // Switch to Preferences tab to verify episode ordering
    const prefsTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Preferences'));
    expect(prefsTab).toBeTruthy();
    await prefsTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('TVDB Aired');

    // Switch back to Providers tab to open TheTVDB / TMDB modals
    const providersTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Providers'));
    await providersTab!.trigger('click');
    await flushPromises();

    // Open TheTVDB config modal
    const setTvdbBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Set API Key');
    expect(setTvdbBtn).toBeTruthy();
    await setTvdbBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Configure TheTVDB');
    expect(wrapper.text()).toContain('TheTVDB v4 API Key');

    // Close and open TMDB config modal
    const cancelBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Cancel');
    await cancelBtn!.trigger('click');
    await flushPromises();

    const configureBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Configure');
    expect(configureBtn).toBeTruthy();
    await configureBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Configure TMDB');
    expect(wrapper.text()).toContain('TMDB API Key / Read Token');
  });

  it('renders GeneralSettingsView Proxy & URLs tab, trusts peer IP, saves, and switches to Diagnostics tab', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings', 'system.users'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    const settingsApi = await import('@/api/settings');
    const wrapper = mount(GeneralSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('General & Proxy');
    expect(wrapper.text()).toContain('Proxy & Auth Diagnostics');
    expect(wrapper.text()).toContain('172.18.0.5');
    expect(wrapper.text()).toContain('Direct / Untrusted');

    const trustBtn = wrapper.findAll('button').find((b) => b.text().includes('Trust IP'));
    expect(trustBtn).toBeTruthy();
    await trustBtn!.trigger('click');
    expect(wrapper.text()).toContain('Unsaved changes');

    const proxyForm = wrapper.findAll('form').find((f) => f.text().includes('Save Proxy Settings'));
    expect(proxyForm).toBeTruthy();
    await proxyForm!.trigger('submit');
    await flushPromises();
    expect(settingsApi.putGeneralSettings).toHaveBeenCalledWith(
      expect.objectContaining({
        public_url: 'https://marquee.lab',
        trusted_proxies: ['172.18.0.5/32'],
      }),
    );

    const diagTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Proxy & Auth Diagnostics'));
    expect(diagTab).toBeTruthy();
    await diagTab!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Live Proxy & Auth Diagnostics');
    expect(wrapper.text()).toContain('203.0.113.42');
    expect(wrapper.text()).toContain('https://marquee.lab/auth/oidc/callback');
  });

  it('shows subpath restart banner in GeneralSettingsView when active_base_path differs from mounted_base_path', async () => {
    const settingsApi = await import('@/api/settings');
    vi.mocked(settingsApi.getProxyDiagnostics).mockResolvedValueOnce({
      observed_peer_ip: '172.18.0.5',
      effective_client_ip: '203.0.113.42',
      effective_origin: 'https://marquee.lab',
      is_https: true,
      matched_trusted_proxy: true,
      active_public_url: 'https://marquee.lab/marquee',
      active_trusted_proxies: ['172.16.0.0/12'],
      active_base_path: '/marquee',
      mounted_base_path: '',
      active_frame_ancestors: "'self'",
      observed_headers: {
        host: 'marquee.lab',
        x_forwarded_for: '203.0.113.42',
        x_forwarded_proto: 'https',
        x_forwarded_host: 'marquee.lab',
        cf_connecting_ip: null,
      },
      detected_forward_auth_headers: {},
      oidc_callback_url: 'https://marquee.lab/marquee/auth/oidc/callback',
      plex_callback_url: 'https://marquee.lab/marquee/login',
      suggestions: [],
    });

    const wrapper = mount(GeneralSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Restart required to apply subpath change');
    expect(wrapper.text()).toContain('/marquee');
  });

  it('renders AuthSettingsView and persists jellyfin.server_url + forward-auth warning in SSO modal', async () => {
    const { useAuthStore } = await import('@/stores/auth');
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings', 'system.users'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: AuthSettingsView },
        { path: '/settings/general', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();
    const wrapper = mount(AuthSettingsView, {
      global: { plugins: [i18n, router], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('SSO');
    expect(wrapper.text()).toContain('EXTERNAL IDENTITY PROVIDERS');

    // Submit form from Local tab and verify jellyfin.server_url is sent (not base_url)
    const { putAuthSettings } = await import('@/api/settings');
    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(putAuthSettings).toHaveBeenCalledWith(
      expect.objectContaining({
        jellyfin: expect.objectContaining({
          server_url: 'http://jellyfin:8096',
          server_type: 'jellyfin',
        }),
      }),
    );

    // Switch to unified SSO tab, open Add SSO Provider modal, pick Forward-Auth, and confirm trusted-proxies warning
    const ssoTab = wrapper.findAll('[role="tab"]').find((b) => b.text().trim() === 'SSO');
    await ssoTab!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('No SSO provider configured');

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add SSO Provider'));
    await addBtn!.trigger('click');
    await flushPromises();
    const forwardChoice = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Reverse Proxy Forward-Auth'));
    await forwardChoice!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('No Trusted Proxies configured');
  });

  it('adds OIDC and Forward-Auth providers via SsoProviderModal and renders configured cards', async () => {
    const { useAuthStore } = await import('@/stores/auth');
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings', 'system.users'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: AuthSettingsView },
        { path: '/settings/general', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();
    const wrapper = mount(AuthSettingsView, {
      global: { plugins: [i18n, router], stubs: { Teleport: true } },
    });
    await flushPromises();

    const ssoTab = wrapper.findAll('[role="tab"]').find((b) => b.text().trim() === 'SSO');
    await ssoTab!.trigger('click');
    await flushPromises();

    // Open Add SSO Provider modal
    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add SSO Provider'));
    await addBtn!.trigger('click');
    await flushPromises();

    // Pick Authentik preset -> updates issuer placeholder & checklist
    const oidcPresetSelect = wrapper.find('select[aria-label="OIDC Identity Provider"]');
    expect(oidcPresetSelect.exists()).toBe(true);
    await oidcPresetSelect.setValue('authentik');
    await flushPromises();
    expect(wrapper.text()).toContain('Authentik checklist');
    const issuerInput = wrapper.find('input[type="url"]');
    expect(issuerInput.attributes('placeholder')).toContain('/application/o/marquee/');

    // Fill Issuer URL + Client ID and save OIDC provider
    await issuerInput.setValue('https://auth.lab/application/o/marquee/');
    const modalForm = wrapper.find('#sso-provider-form');
    const clientIdInput = modalForm.findAll('input[type="text"]')[1];
    await clientIdInput.setValue('marquee-client');
    await modalForm.trigger('submit');
    await flushPromises();

    // Configured OIDC card now appears on the SSO tab
    expect(wrapper.text()).toContain('Authentik');
    expect(wrapper.text()).toContain('https://auth.lab/application/o/marquee/');
    expect(wrapper.text()).toContain('OIDC / SSO');
  });

  it('renders UsersAccessSettingsView users and roles, defaults new users to Viewer, and prevents self-delete', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: 'u1',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.users', 'system.settings', 'library.view', 'calendar.view', 'queue.view'],
      read_only_mode: false,
    });
    const wrapper = mount(UsersAccessSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' }, Teleport: true } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('admin');
    expect(wrapper.text()).toContain('Admin');
    expect(wrapper.text()).toContain('You');

    // Self-delete button must be disabled.
    const deleteSelfBtn = wrapper.find('button[aria-label="Delete user admin"]');
    expect(deleteSelfBtn.exists()).toBe(true);
    expect((deleteSelfBtn.element as HTMLButtonElement).disabled).toBe(true);

    // Open Add User modal -> Viewer (least-privilege) must be selected, NOT Admin!
    const addUserBtn = wrapper.findAll('button').find((b) => b.text().includes('Add User'));
    await addUserBtn!.trigger('click');
    await flushPromises();
    const roleBtns = wrapper.findAll('#iam-user-form button[type="button"]');
    const viewerRoleBtn = roleBtns.find((b) => b.text().trim() === 'Viewer');
    const adminRoleBtn = roleBtns.find((b) => b.text().trim() === 'Admin');
    expect(viewerRoleBtn?.classes()).toContain('bg-accent');
    expect(adminRoleBtn?.classes()).not.toContain('bg-accent');
  });

  it('renders IntegrationsSettingsView API keys presets and pointer to *arr & API Endpoints', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: [
        'library.view',
        'library.manage',
        'library.delete',
        'queue.view',
        'queue.manage',
        'system.audit',
        'system.settings',
      ],
      read_only_mode: false,
    });
    const wrapper = mount(IntegrationsSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Jellyseerr');
    expect(wrapper.text()).toContain('mq_live_ab');
    expect(wrapper.text()).toContain('View *arr & API Endpoints');

    // Verify key ecosystem presets are present and select expected least-privilege scopes
    for (const label of [
      'Seerr / Jellyseerr',
      'Bazarr',
      'Recyclarr / Profilarr',
      'Homepage / Homarr',
      'Maintainerr',
      'Huntarr / Cleanuparr',
      'nzb360 / LunaSea',
    ]) {
      expect(wrapper.text()).toContain(label);
    }

    const seerrBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Seerr / Jellyseerr');
    await seerrBtn!.trigger('click');
    await flushPromises();
    const checkedScopes = () =>
      wrapper
        .findAll('input[type="checkbox"]')
        .filter((cb) => (cb.element as HTMLInputElement).checked)
        .map((cb) => cb.element.parentElement?.textContent?.trim());
    expect(checkedScopes()).toEqual(
      expect.arrayContaining(['library.view', 'library.manage', 'queue.view', 'queue.manage']),
    );

    const bazarrBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Bazarr');
    await bazarrBtn!.trigger('click');
    await flushPromises();
    expect(checkedScopes()).toEqual(
      expect.arrayContaining(['library.view', 'library.manage', 'queue.view']),
    );

    const maintainerrBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Maintainerr');
    await maintainerrBtn!.trigger('click');
    await flushPromises();
    expect(checkedScopes()).toEqual(
      expect.arrayContaining(['library.view', 'library.manage', 'library.delete', 'queue.view']),
    );
  });

  it('formats audit log events into user-friendly language and paginates at 25/50 per page', async () => {
    const formatted = formatAuditEvent({
      id: '1',
      event_type: 'media.target_deleted',
      user_id: null,
      provider: null,
      ip_address: '203.0.113.10',
      details: { add_import_exclusion: false, delete_files: false, target_id: 18941 },
      created_at: '2026-12-16T02:17:00Z',
    });
    expect(formatted.label).toBe('Library Entry Removed');
    expect(formatted.summary).toBe('Removed target #18941 (files kept on disk).');

    const deletedWithFiles = formatAuditEvent({
      id: '2',
      event_type: 'media.target_deleted',
      user_id: null,
      provider: null,
      ip_address: null,
      details: { add_import_exclusion: true, delete_files: true, target_id: 42 },
      created_at: '2026-12-16T02:18:00Z',
    });
    expect(deletedWithFiles.summary).toBe(
      'Removed target #42 (files deleted from disk, added to import exclusions).',
    );

    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: [
        'library.view',
        'library.manage',
        'library.delete',
        'queue.view',
        'queue.manage',
        'system.audit',
        'system.settings',
      ],
      read_only_mode: false,
    });

    const listAuditLogsMock = vi.mocked(securityApi.listAuditLogs);
    listAuditLogsMock.mockClear().mockResolvedValue({
      items: [
        {
          id: '101',
          event_type: 'media.target_deleted',
          user_id: null,
          provider: null,
          ip_address: '203.0.113.10',
          details: { add_import_exclusion: false, delete_files: false, target_id: 18941 },
          created_at: '2026-12-16T02:17:00Z',
        },
      ],
      total: 60,
      page: 1,
      page_size: 25,
      has_more: true,
    });

    const wrapper = mount(SystemSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();

    const auditTab = wrapper.findAll('[role="tab"]').find((b) => b.text().includes('Audit Log'));
    expect(auditTab).toBeDefined();
    await auditTab!.trigger('click');
    await flushPromises();

    expect(listAuditLogsMock).toHaveBeenCalledWith(
      expect.objectContaining({ page: 1, page_size: 25 }),
    );
    expect(wrapper.text()).toContain('Library Entry Removed');
    expect(wrapper.text()).toContain('Removed target #18941 (files kept on disk).');
    expect(wrapper.text()).toContain('Page 1 of 3');
    expect(wrapper.find('pre').exists()).toBe(false);

    const rawToggle = wrapper.findAll('button').find((b) => b.text().includes('Show raw details'));
    expect(rawToggle).toBeDefined();
    await rawToggle!.trigger('click');
    expect(wrapper.find('pre').text()).toContain('media.target_deleted');

    const perPageSelect = wrapper.find('select[aria-label="Audit entries per page"]');
    await perPageSelect.setValue('50');
    await flushPromises();
    expect(listAuditLogsMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ page: 1, page_size: 50 }),
    );
  });

  it('renders SystemSettingsView runtime status and diagnostics', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings', 'system.audit', 'system.users'],
      read_only_mode: false,
    });
    const wrapper = mount(SystemSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('2.0.0-alpha.1');
    expect(wrapper.text()).toContain('No health issues detected.');
  });

  it('isolates SystemSettingsView to Audit Log only for system.audit-only principals', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000099',
      username: 'auditor',
      email: 'auditor@example.com',
      roles: ['Auditor'],
      permissions: ['system.audit'],
      read_only_mode: false,
    });
    vi.mocked(systemApi.getSystemStatus).mockClear();
    vi.mocked(securityApi.listAuditLogs).mockClear().mockResolvedValue({
      items: [],
      total: 0,
      page: 1,
      page_size: 25,
      has_more: false,
    });
    const wrapper = mount(SystemSettingsView, {
      global: { plugins: [i18n], stubs: { RouterLink: { template: '<a><slot /></a>' } } },
    });
    await flushPromises();
    expect(wrapper.findAll('[role="tab"]').map((t) => t.text())).toEqual(['Audit Log']);
    expect(systemApi.getSystemStatus).not.toHaveBeenCalled();
    expect(securityApi.listAuditLogs).toHaveBeenCalledTimes(1);
  });

  it('SystemBackupsTab supports SQLite snapshots, staged DB restore banner/cancel, and PostgreSQL guidance', async () => {
    const backups = [
      {
        filename: 'marquee-db-20260101-120000-abc123.sqlite',
        kind: 'sqlite_database' as const,
        size_bytes: 524_288,
        created_at: '2026-01-01T12:00:00Z',
      },
      {
        filename: 'marquee-backup-20260101-120000-def456.json',
        kind: 'config_json' as const,
        size_bytes: 4096,
        created_at: '2026-01-01T12:00:00Z',
      },
    ];

    const wrapper = mount(SystemBackupsTab, {
      props: {
        backups,
        canRestoreBackups: true,
        databaseBackend: 'sqlite',
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Create Full DB Backup');
    expect(wrapper.text()).toContain('Export Settings (.json)');
    expect(wrapper.text()).toContain('Full DB (.sqlite)');
    expect(wrapper.text()).toContain('Settings (.json)');

    // Clicking Create Full DB Backup sends kind: 'sqlite_database'.
    const fullDbBtn = wrapper.findAll('button').find((b) => b.text().includes('Create Full DB Backup'));
    expect(fullDbBtn).toBeDefined();
    await fullDbBtn!.trigger('click');
    await flushPromises();
    expect(systemApi.createBackup).toHaveBeenCalledWith({ kind: 'sqlite_database' });

    // Clicking Restore on the .sqlite row opens ConfirmModal and stages restore on confirm.
    const restoreBtns = wrapper.findAll('button').filter((b) => b.text().trim() === 'Restore');
    expect(restoreBtns.length).toBe(2);
    await restoreBtns[0].trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('Stage Database Restore');
    const stageConfirmBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Stage Restore');
    expect(stageConfirmBtn).toBeDefined();
    await stageConfirmBtn!.trigger('click');
    await flushPromises();
    expect(systemApi.stageDbRestore).toHaveBeenCalledWith('marquee-db-20260101-120000-abc123.sqlite');
    expect(wrapper.text()).toContain('Restart Marquee to complete the database restore');

    // Clicking Cancel Pending Restore clears the banner.
    const cancelPendingBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Cancel Pending Restore'));
    expect(cancelPendingBtn).toBeDefined();
    await cancelPendingBtn!.trigger('click');
    await flushPromises();
    expect(systemApi.cancelStagedDbRestore).toHaveBeenCalled();
    expect(wrapper.text()).not.toContain('Pending Database Restore');

    // PostgreSQL mode renders pg_dump guidance and settings-only button.
    const pgWrapper = mount(SystemBackupsTab, {
      props: {
        backups: [backups[1]],
        canRestoreBackups: true,
        databaseBackend: 'postgres',
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(pgWrapper.text()).toContain('Create Settings Backup (.json)');
    expect(pgWrapper.text()).toContain('pg_dump');
    expect(pgWrapper.text()).not.toContain('Create Full DB Backup');

    // Non-Admin (canRestoreBackups: false) hides Download (Admin session only) and Restore, while keeping .json Delete.
    const nonAdminWrapper = mount(SystemBackupsTab, {
      props: {
        backups,
        canRestoreBackups: false,
        databaseBackend: 'sqlite',
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();
    const downloadLinks = nonAdminWrapper.findAll('a[download]').map((a) => a.attributes('download'));
    expect(downloadLinks).toEqual([]);
    const deleteLabels = nonAdminWrapper
      .findAll('button[aria-label^="Delete backup "]')
      .map((b) => b.attributes('aria-label'));
    expect(deleteLabels).toEqual(['Delete backup marquee-backup-20260101-120000-def456.json']);
    expect(nonAdminWrapper.findAll('button').filter((b) => b.text().trim() === 'Restore')).toHaveLength(0);
  });

  it('SmtpSettingsCard uses design-system .field classes (never nonexistent .input)', async () => {
    const wrapper = mount(SmtpSettingsCard, { global: { plugins: [i18n] } });
    await flushPromises();
    expect(wrapper.findAll('.input')).toHaveLength(0);
    expect(wrapper.findAll('input.field, select.field').length).toBeGreaterThanOrEqual(9);
  });

  it('NotificationChannelModal preserves multiline Apprise URLs across Show/Hide and isolates provider payloads', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings'],
      read_only_mode: false,
    });

    const createMock = vi.mocked(integrationsApi.createNotificationChannel);
    createMock.mockClear();

    const wrapper = mount(NotificationChannelModal, {
      props: { open: true, editing: null },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Enter a Discord webhook secret first, then switch provider to Apprise.
    await wrapper.find('#notif-discord-webhook-url').setValue('https://discord.com/api/webhooks/1/secret');
    await wrapper.find('select').setValue('apprise');
    await flushPromises();

    // Enter multiline Apprise URLs in hidden (default) state, toggle Show -> Hide -> Show, verify newline intact.
    const multiline = 'slack://TokenA/TokenB/TokenC\nmailto://user:pass@example.com';
    const urlsEl = wrapper.find<HTMLTextAreaElement>('#notif-apprise-urls');
    expect(urlsEl.element.tagName).toBe('TEXTAREA');
    await urlsEl.setValue(multiline);

    const toggleBtn = wrapper.find('button[aria-label="Show secrets"]');
    await toggleBtn.trigger('click');
    await flushPromises();
    await wrapper.find('button[aria-label="Hide secrets"]').trigger('click');
    await flushPromises();
    expect(wrapper.find<HTMLTextAreaElement>('#notif-apprise-urls').element.value).toBe(multiline);

    // Fill required fields and submit: Discord webhook_url must NOT leak into Apprise payload.
    const nameInput = wrapper.findAll('input[type="text"]')[0];
    await nameInput.setValue('Homelab Apprise');
    await wrapper.find('input[type="url"]').setValue('http://apprise:8000');
    await wrapper.find('#notif-channel-form').trigger('submit');
    await flushPromises();

    expect(createMock).toHaveBeenCalledTimes(1);
    const sent = createMock.mock.calls[0][0];
    expect(sent.channel_type).toBe('apprise');
    expect(sent.secrets?.webhook_url).toBeNull();
    expect(sent.secrets?.apprise_urls).toBe(multiline);
  });

  it('TvdbConfigModal renders saveError and never emits hidden setDefaultTvdbOrdering=true', async () => {
    const wrapper = mount(TvdbConfigModal, {
      props: {
        open: true,
        hasTvdbKey: false,
        hasTvdbPin: false,
        initialBaseUrl: '',
        currentDefaultOrdering: 'tmdb_aired',
        relayActive: true,
        saving: false,
        saveError: 'Invalid TVDB base URL',
      },
      global: {
        plugins: [i18n],
        stubs: { Teleport: true },
      },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('Invalid TVDB base URL');
    expect(wrapper.find('input[type="checkbox"]').exists()).toBe(false);

    await wrapper.find('form').trigger('submit');
    const emitted = wrapper.emitted('save');
    expect(emitted).toBeTruthy();
    expect(emitted![0][0]).toEqual({
      apiKey: '',
      pin: '',
      baseUrl: '',
      setDefaultTvdbOrdering: false,
    });
  });
});

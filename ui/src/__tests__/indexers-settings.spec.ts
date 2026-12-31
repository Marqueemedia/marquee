/**
 * Regression tests for Wave 5D indexer settings persistence, RBAC/safe-mode gating,
 * and stale probe cancellation.
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import IndexersSettingsView from '@/views/settings/IndexersSettingsView.vue';
import IndexerFormModal from '@/components/settings/IndexerFormModal.vue';
import { useAuthStore } from '@/stores/auth';

const listIndexersMock = vi.fn();
const listDownloadClientsMock = vi.fn();
const getProwlarrConfigMock = vi.fn();
const getAutomationSettingsMock = vi.fn();
const putAutomationSettingsMock = vi.fn();
const listTagsMock = vi.fn();
const testIndexerConfigMock = vi.fn();

vi.mock('@/api/acquisition', () => ({
  listIndexers: (...args: unknown[]) => listIndexersMock(...args),
  listDownloadClients: (...args: unknown[]) => listDownloadClientsMock(...args),
  getProwlarrConfig: (...args: unknown[]) => getProwlarrConfigMock(...args),
  getAutomationSettings: (...args: unknown[]) => getAutomationSettingsMock(...args),
  putAutomationSettings: (...args: unknown[]) => putAutomationSettingsMock(...args),
  deleteIndexer: vi.fn(),
  testIndexer: vi.fn(),
  testIndexerConfig: (...args: unknown[]) => testIndexerConfigMock(...args),
  createIndexer: vi.fn(),
  updateIndexer: vi.fn(),
  resetIndexerHealth: vi.fn(),
  runRssSync: vi.fn(),
  runSearchSweep: vi.fn(),
  saveProwlarrConfig: vi.fn(),
  testProwlarr: vi.fn(),
  syncProwlarr: vi.fn(),
}));

vi.mock('@/api/settings', () => ({
  getAutomationSettings: (...args: unknown[]) => getAutomationSettingsMock(...args),
  putAutomationSettings: (...args: unknown[]) => putAutomationSettingsMock(...args),
}));

vi.mock('@/api/tags', () => ({
  listTags: (...args: unknown[]) => listTagsMock(...args),
}));

function seedAuth(permissions: string[], readOnlyMode = false): void {
  const auth = useAuthStore();
  auth.adoptPrincipal({
    user_id: '00000000-0000-0000-0000-000000000001',
    username: 'tester',
    email: null,
    roles: ['Admin'],
    permissions,
    read_only_mode: readOnlyMode,
  });
}

describe('Wave 5D IndexersSettingsView & IndexerFormModal hardening', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    listIndexersMock.mockResolvedValue([]);
    listDownloadClientsMock.mockResolvedValue([]);
    getProwlarrConfigMock.mockResolvedValue({
      base_url: '',
      has_api_key: false,
      sync_indexers: true,
      tag_filter: '',
      last_synced_at: null,
    });
    listTagsMock.mockResolvedValue([]);
    getAutomationSettingsMock.mockResolvedValue({
      rss_sync_interval_minutes: 15,
      missing_upgrade_sweep_interval_minutes: 60,
      sweep_batch_size: 25,
      sweep_cooldown_hours: 24,
      max_auto_grabs_per_hour: 10,
      protocol_preference: 'prefer_usenet',
      propers_repacks_policy: 'prefer_and_upgrade',
      auto_search_on_add: true,
      broadcast_pre_air_guard_enabled: true,
      sequel_warmup_enabled: false,
      cross_seed_webhook_url: null,
      cross_seed_has_api_key: false,
    });
    putAutomationSettingsMock.mockImplementation(async (body: Record<string, unknown>) => body);
  });

  it('re-fetches fresh automation settings on save to preserve concurrent Cross-Seed and protocol_preference', async () => {
    seedAuth(['system.settings', 'queue.manage']);
    const wrapper = mount(IndexersSettingsView, {
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Simulate another tab saving Cross-Seed webhook & changing protocol_preference.
    getAutomationSettingsMock.mockResolvedValueOnce({
      rss_sync_interval_minutes: 15,
      missing_upgrade_sweep_interval_minutes: 60,
      sweep_batch_size: 25,
      sweep_cooldown_hours: 24,
      max_auto_grabs_per_hour: 10,
      protocol_preference: 'prefer_torrent',
      propers_repacks_policy: 'do_not_upgrade',
      auto_search_on_add: true,
      broadcast_pre_air_guard_enabled: true,
      sequel_warmup_enabled: false,
      cross_seed_webhook_url: 'https://cross-seed.local/api/webhook',
      cross_seed_has_api_key: true,
    });

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Search & RSS'))!
      .trigger('click');
    await flushPromises();

    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(getAutomationSettingsMock).toHaveBeenCalledTimes(2);
    expect(putAutomationSettingsMock).toHaveBeenCalledWith(
      expect.objectContaining({
        protocol_preference: 'prefer_torrent',
        cross_seed_webhook_url: 'https://cross-seed.local/api/webhook',
        cross_seed_api_key: null,
      }),
    );
  });

  it('disables Search & RSS save when automation settings fail to load', async () => {
    seedAuth(['system.settings', 'queue.manage']);
    getAutomationSettingsMock.mockRejectedValueOnce(new Error('network down'));

    const wrapper = mount(IndexersSettingsView, {
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Search & RSS'))!
      .trigger('click');
    await flushPromises();

    const saveBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Save Search Automation'));
    expect(saveBtn).toBeDefined();
    expect(saveBtn!.attributes('disabled')).toBeDefined();
    expect(putAutomationSettingsMock).not.toHaveBeenCalled();
  });

  it('hides RSS/Sweep without queue.manage and disables them in Read-Only Safe Mode', async () => {
    seedAuth(['system.settings']);
    const noQueue = mount(IndexersSettingsView, {
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();
    expect(noQueue.text()).not.toContain('Run RSS Sync');
    expect(noQueue.text()).not.toContain('Run Wanted Sweep');

    seedAuth(['system.settings', 'queue.manage'], true);
    const readOnly = mount(IndexersSettingsView, {
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();
    const rssBtn = readOnly.findAll('button').find((b) => b.text().includes('Run RSS Sync'));
    const sweepBtn = readOnly.findAll('button').find((b) => b.text().includes('Run Wanted Sweep'));
    expect(rssBtn?.attributes('disabled')).toBeDefined();
    expect(sweepBtn?.attributes('disabled')).toBeDefined();
  });

  it('aborts and ignores stale testIndexerConfig results when switching indexers', async () => {
    let resolveFirst!: (val: unknown) => void;
    let firstSignal!: AbortSignal;
    testIndexerConfigMock.mockImplementationOnce((_body: unknown, signal: AbortSignal) => {
      firstSignal = signal;
      return new Promise((res) => {
        resolveFirst = res;
      });
    });

    const idxA = {
      id: '1',
      name: 'Indexer A',
      protocol: 'torznab',
      base_url: 'https://a.example',
      api_path: '/api',
      has_api_key: true,
      categories: [2000],
      enabled: true,
      enable_rss: true,
      enable_automatic_search: true,
      enable_interactive_search: true,
      priority: 10,
      rate_limit_per_min: 30,
      minimum_seeders: 1,
      freeleech_mode: 'none',
      skip_stalled_strikes: false,
      allow_insecure_tls: false,
      use_proxy: false,
      tag_ids: [],
    };
    const idxB = { ...idxA, id: '2', name: 'Indexer B', base_url: 'https://b.example' };

    const wrapper = mount(IndexerFormModal, {
      props: { open: true, editing: idxA as never },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const testBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Test'));
    expect(testBtn).toBeDefined();
    await testBtn!.trigger('click');
    await flushPromises();

    await wrapper.setProps({ editing: idxB as never });
    await flushPromises();
    expect(firstSignal.aborted).toBe(true);

    resolveFirst({ categories: [{ id: 5070, name: 'Anime' }] });
    await flushPromises();
    expect(wrapper.text()).not.toContain('discovered 1 categories');
  });
});

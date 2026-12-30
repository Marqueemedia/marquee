import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import LeavingSoonShelf from '@/components/retention/LeavingSoonShelf.vue';
import RetentionSettingsView from '@/views/settings/RetentionSettingsView.vue';
import type {
  LeavingSoonItemResponse,
  RetentionPresetSpec,
  RetentionPreviewResponse,
  RetentionRuleResponse,
} from '@/api/retention';
import { useAuthStore } from '@/stores/auth';

const mockListPresets = vi.fn();
const mockListRules = vi.fn();
const mockCreateRule = vi.fn();
const mockGetWatchSyncStatus = vi.fn();
const mockListHistory = vi.fn();
const mockPreviewRule = vi.fn();
const mockListLeavingSoon = vi.fn();
const mockKeepLeavingSoonItem = vi.fn();

vi.mock('@/api/retention', () => ({
  listRetentionPresets: (...a: unknown[]) => mockListPresets(...a),
  listRetentionRules: (...a: unknown[]) => mockListRules(...a),
  createRetentionRule: (...a: unknown[]) => mockCreateRule(...a),
  updateRetentionRule: vi.fn(),
  deleteRetentionRule: vi.fn(),
  previewRetentionRule: (...a: unknown[]) => mockPreviewRule(...a),
  listRetentionHistory: (...a: unknown[]) => mockListHistory(...a),
  getWatchSyncStatus: (...a: unknown[]) => mockGetWatchSyncStatus(...a),
  listLeavingSoon: (...a: unknown[]) => mockListLeavingSoon(...a),
  keepLeavingSoonItem: (...a: unknown[]) => mockKeepLeavingSoonItem(...a),
  triggerRetentionEvaluate: vi.fn(),
  triggerRetentionExecute: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([
    { id: '1', name: 'Movies', media_type: 'movie', root_folders: [] },
    { id: '2', name: 'TV Series', media_type: 'series', root_folders: [] },
  ]),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([
    { id: '10', name: 'Movies 4K', media_type: 'movie', mode: 'simple' },
    { id: '20', name: 'TV 1080p', media_type: 'series', mode: 'simple' },
  ]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([{ id: '5', name: 'keep' }]),
}));

const samplePreset: RetentionPresetSpec = {
  id: 'watched_request_cleanup',
  name: 'Watched Request Cleanup',
  description: 'Remove requested movies watched 30+ days ago.',
  rule: {
    trigger_mode: 'scheduled',
    trigger_free_gb: null,
    target_free_gb: null,
    grace_days: 14,
    scope: {
      library_ids: [],
      media_types: [],
      quality_profile_ids: [],
      include_tag_ids: [],
      exclude_tag_ids: [],
    },
    conditions: {
      unwatched_only: false,
      exclude_on_watchlist: true,
      series_ended_only: false,
    },
    action_kind: 'prune_target',
    keep_unmonitored_target: false,
    action_config: {},
    add_import_exclusion: true,
    respect_active_seeding: true,
  },
};

const sampleRule: RetentionRuleResponse = {
  id: 1,
  name: 'Watched Movies',
  enabled: true,
  dry_run: true,
  priority: 10,
  rule: samplePreset.rule,
  created_at: '2026-12-01T00:00:00Z',
  updated_at: '2026-12-01T00:00:00Z',
};

const samplePreview: RetentionPreviewResponse = {
  rule_id: 1,
  rule_name: 'Watched Movies',
  gates: [
    { gate: 'watch_sync_freshness', passed: true, detail: null },
    { gate: 'root_mount_and_writable', passed: true, detail: null },
    { gate: 'active_stream_and_in_progress', passed: true, detail: null },
    { gate: 'seeding_and_hardlink_guard', passed: true, detail: null },
    { gate: 'blast_radius_circuit_breaker', passed: true, detail: null },
  ],
  halted_reason: null,
  candidates: [
    {
      version_target_id: '100',
      media_item_id: '10',
      title: 'Inception',
      reclaimable_bytes: 5_000_000_000,
      hardlinked_seeding: false,
      reasons: ['last watched >= 30d ago'],
    },
  ],
  skipped_active_stream: 1,
  skipped_in_progress: 0,
  skipped_seeding_protected: 2,
  skipped_hardlink_zero_reclaim: 0,
  total_reclaimable_bytes: 5_000_000_000,
};

const sampleLeavingSoon: LeavingSoonItemResponse = {
  id: 7,
  rule_id: 1,
  rule_name: 'Watched Movies',
  media_item_id: '10',
  version_target_id: '100',
  title: 'Dune',
  media_type: 'movie',
  year: 2021,
  poster_url: null,
  action_kind: 'prune_target',
  state: 'leaving_soon',
  reclaimable_bytes: 8_000_000_000,
  hardlinked_seeding: false,
  reasons: ['last watched >= 30d ago'],
  staged_at: '2026-12-20T00:00:00Z',
  scheduled_action_at: '2027-01-03T00:00:00Z',
  days_remaining: 5,
};

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:pathMatch(.*)*', component: { template: '<div />' } }],
  });
}

function setUserPerms(permissions: string[], _isAdmin = false) {
  const auth = useAuthStore();
  auth.$patch({
    initialized: true,
    principal: {
      user_id: 'u-1',
      username: 'tester',
      email: null,
      roles: [],
      permissions,
      read_only_mode: false,
    },
  });
}

describe('RetentionSettingsView & LeavingSoonShelf', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockListPresets.mockResolvedValue([samplePreset]);
    mockListRules.mockResolvedValue([sampleRule]);
    mockGetWatchSyncStatus.mockResolvedValue([]);
    mockListHistory.mockResolvedValue([]);
    mockPreviewRule.mockResolvedValue(samplePreview);
    mockListLeavingSoon.mockResolvedValue([sampleLeavingSoon]);
    mockKeepLeavingSoonItem.mockResolvedValue(undefined);
  });

  it('RetentionSettingsView renders presets, rules, 5 safety-gate preview, and gates mutations on system.settings + library.delete', async () => {
    setUserPerms(['system.settings', 'library.view']);
    const router = makeRouter();
    const wrapper = mount(RetentionSettingsView, {
      global: { plugins: [i18n, router], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(wrapper.findAll('[data-retention-preset]').length).toBe(1);
    expect(wrapper.findAll('[data-retention-rule-row]').length).toBe(1);
    expect(wrapper.find('[data-new-rule]').exists()).toBe(false);
    expect(wrapper.find('[data-run-evaluate]').exists()).toBe(false);

    await wrapper.find('[data-preview-rule]').trigger('click');
    await flushPromises();
    expect(mockPreviewRule).toHaveBeenCalledWith(1);
    expect(wrapper.findAll('[data-safety-gate]').length).toBe(5);
    expect(wrapper.text()).toContain('Inception');

    wrapper.unmount();

    // With library.delete + system.settings, mutation buttons appear and rule editor exposes Scope & Conditions.
    setUserPerms(['system.settings', 'library.view', 'library.delete']);
    mockCreateRule.mockResolvedValue(sampleRule);
    const adminWrapper = mount(RetentionSettingsView, {
      global: { plugins: [i18n, router], stubs: { Teleport: true } },
    });
    await flushPromises();
    expect(adminWrapper.find('[data-new-rule]').exists()).toBe(true);
    expect(adminWrapper.find('[data-run-evaluate]').exists()).toBe(true);
    expect(adminWrapper.find('[data-run-execute]').exists()).toBe(true);

    await adminWrapper.find('[data-new-rule]').trigger('click');
    await flushPromises();
    expect(adminWrapper.text()).toContain('Ended series only');
    await adminWrapper.find('[data-retention-scope-media="movie"]').trigger('click');
    await flushPromises();
    expect(adminWrapper.text()).not.toContain('Ended series only');
    adminWrapper.unmount();
  });

  it('LeavingSoonShelf hides when empty and gates Keep Permanently on library.manage || requests.manage', async () => {
    const router = makeRouter();
    setUserPerms(['library.view']);
    mockListLeavingSoon.mockResolvedValueOnce([]);
    const emptyWrapper = mount(LeavingSoonShelf, { global: { plugins: [i18n, router] } });
    await flushPromises();
    expect(emptyWrapper.find('[data-leaving-soon-shelf]').exists()).toBe(false);

    mockListLeavingSoon.mockResolvedValueOnce([sampleLeavingSoon]);
    const viewerWrapper = mount(LeavingSoonShelf, { global: { plugins: [i18n, router] } });
    await flushPromises();
    expect(viewerWrapper.find('[data-leaving-soon-shelf]').exists()).toBe(true);
    expect(viewerWrapper.text()).toContain('Leaves in 5d');
    expect(viewerWrapper.find('[data-keep-permanently]').exists()).toBe(false);

    setUserPerms(['library.view', 'requests.manage']);
    mockListLeavingSoon.mockResolvedValueOnce([sampleLeavingSoon]);
    const staffWrapper = mount(LeavingSoonShelf, { global: { plugins: [i18n, router] } });
    await flushPromises();
    const keepBtn = staffWrapper.find('[data-keep-permanently]');
    expect(keepBtn.exists()).toBe(true);
    await keepBtn.trigger('click');
    await flushPromises();
    expect(mockKeepLeavingSoonItem).toHaveBeenCalledWith(7);
    expect(staffWrapper.find('[data-leaving-soon-shelf]').exists()).toBe(false);
  });
});

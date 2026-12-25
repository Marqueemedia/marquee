import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import VersionsSettingsView from '@/views/settings/VersionsSettingsView.vue';
import MoveTargetModal from '@/components/media/MoveTargetModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { VersionTargetDetailResponse } from '@/api/targets';

vi.mock('vue-router', async (importOriginal) => {
  const actual = await importOriginal<typeof import('vue-router')>();
  return {
    ...actual,
    useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
    useRoute: () => ({ path: '/settings/versions', query: {}, params: {} }),
  };
});

const mockGetRoutingSettings = vi.fn();
const mockPutRoutingSettings = vi.fn();
const mockListRoutingRules = vi.fn();
const mockReorderRoutingRules = vi.fn();
const mockEvaluateRouting = vi.fn();
const mockPreviewRoutingReconcile = vi.fn();
const mockApplyRoutingReconcile = vi.fn();
const mockMoveTarget = vi.fn();

vi.mock('@/api/routing', () => ({
  getVersionsSettings: (...args: unknown[]) => mockGetRoutingSettings(...args),
  updateVersionsSettings: (...args: unknown[]) => mockPutRoutingSettings(...args),
  listRoutingRules: (...args: unknown[]) => mockListRoutingRules(...args),
  createRoutingRule: vi.fn(),
  updateRoutingRule: vi.fn(),
  deleteRoutingRule: vi.fn(),
  reorderRoutingRules: (...args: unknown[]) => mockReorderRoutingRules(...args),
  evaluateRouting: (...args: unknown[]) => mockEvaluateRouting(...args),
  previewRoutingReconcile: (...args: unknown[]) => mockPreviewRoutingReconcile(...args),
  applyRoutingReconcile: (...args: unknown[]) => mockApplyRoutingReconcile(...args),
}));

vi.mock('@/api/media', () => ({
  listGenres: vi.fn().mockResolvedValue([{ id: '1', name: 'Sci-Fi' }]),
}));

vi.mock('@/api/targets', () => ({
  moveTarget: (...args: unknown[]) => mockMoveTarget(...args),
}));

const sampleLibraries: LibraryResponse[] = [
  {
    id: '1',
    name: 'Movies',
    media_type: 'movie',
    enabled: true,
    is_default: true,
    root_folders: [{ id: '10', library_id: '1', path: '/mnt/media/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
    default_tags: [],
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    scan_quality_profile_mode: 'none',
    scan_label_mode: 'auto',
    scan_custom_label: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '2',
    name: '4K Movies',
    media_type: 'movie',
    enabled: true,
    is_default: false,
    root_folders: [{ id: '20', library_id: '2', path: '/mnt/media/4k', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
    default_tags: [],
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    scan_quality_profile_mode: 'none',
    scan_label_mode: 'auto',
    scan_custom_label: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
];

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockImplementation(() => Promise.resolve(sampleLibraries)),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([
    { id: '100', name: 'Ultra-HD 4K', upgrade_allowed: true, items: [], created_at: '2026-01-01T00:00:00Z', updated_at: '2026-01-01T00:00:00Z' },
  ]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([
    { id: '5', name: '4k', created_at: '2026-01-01T00:00:00Z' },
  ]),
}));

function setUserPermissions(perms: string[]): void {
  const auth = useAuthStore();
  auth.principal = {
    user_id: '00000000-0000-0000-0000-000000000001',
    username: 'admin',
    email: null,
    roles: ['Admin'],
    permissions: perms,
    read_only_mode: false,
  };
}

describe('Versions & Multi-Library Settings and MoveTargetModal', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockGetRoutingSettings.mockResolvedValue({
      folder_layout: 'shared_folder',
      default_label_from_library: true,
    });
    mockPutRoutingSettings.mockImplementation((body) => Promise.resolve(body));
    const emptyConditions = {
      resolutions: [],
      hdr_mode: 'any',
      hdr_formats: [],
      quality_profile_ids: [],
      tag_ids: [],
      genre_ids: [],
      content_ratings: [],
      original_languages: [],
      edition_regex: null,
    };
    mockListRoutingRules.mockResolvedValue([
      {
        id: '1',
        name: '4K to 4K Movies',
        enabled: true,
        priority: 0,
        media_type: 'movie',
        conditions: { ...emptyConditions, quality_profile_ids: ['100'] },
        dest_library_id: '2',
        dest_root_folder_id: '20',
        version_label_template: '4K',
        edition_override: null,
        folder_layout_override: null,
        apply_to_unified_arr: false,
        relocate_on_import: true,
        conflict_policy: 'warn',
        stop_processing: true,
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
      {
        id: '2',
        name: 'Fallback Movies',
        enabled: true,
        priority: 1,
        media_type: 'movie',
        conditions: { ...emptyConditions },
        dest_library_id: '1',
        dest_root_folder_id: '10',
        version_label_template: null,
        edition_override: null,
        folder_layout_override: null,
        apply_to_unified_arr: false,
        relocate_on_import: true,
        conflict_policy: 'warn',
        stop_processing: true,
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
    ]);
    mockReorderRoutingRules.mockImplementation(() => mockListRoutingRules());
    mockEvaluateRouting.mockResolvedValue({
      evaluation: {
        matched_rule_id: '1',
        matched_rule_name: '4K to 4K Movies',
        target_library_id: '2',
        target_root_folder_id: '20',
        default_label: '4K',
        apply_to_unified_arr: false,
        auto_move_on_retag: false,
        relocate_on_import: true,
        import_conflict_policy: 'warn',
        trace: [
          {
            rule_id: '1',
            rule_name: '4K to 4K Movies',
            priority: 0,
            enabled: true,
            matched: true,
            failed_conditions: [],
          },
        ],
      },
      target_library_name: '4K Movies',
      target_root_folder_path: '/mnt/media/4k',
      resolved_label: '4K',
      folder_layout: 'shared_folder',
      existing_siblings: [],
      collision: null,
    });
    mockPreviewRoutingReconcile.mockResolvedValue([
      {
        version_target_id: '99',
        media_item_id: '50',
        title: 'Dune',
        year: 2021,
        media_type: 'movie',
        current_label: 'Standard',
        current_library_id: '1',
        current_library_name: 'Movies',
        current_root_folder_id: '10',
        current_root_folder_path: '/mnt/media/movies',
        current_folder_path: 'Dune (2021)',
        dest_library_id: '2',
        dest_library_name: '4K Movies',
        dest_root_folder_id: '20',
        dest_root_folder_path: '/mnt/media/4k',
        suggested_label: '4K',
        suggested_folder_path: 'Dune (2021)',
        matched_rule_id: '1',
        matched_rule_name: '4K to 4K Movies',
        file_count: 1,
        total_size_bytes: 5000,
        best_resolution: '2160p',
        best_hdr: 'DV',
        existing_siblings: [
          { target_id: '101', label: 'Existing 4K', folder_path: 'Dune (2021)', file_count: 1 },
        ],
        collision: {
          level: 'same_library',
          reason: 'Destination library already has a sibling target.',
        },
      },
    ]);
    mockApplyRoutingReconcile.mockResolvedValue({
      job_id: '777',
      kind: 'reconcile_routing',
      status: 'queued',
    });
    mockMoveTarget.mockResolvedValue({
      job_id: '888',
      kind: 'move_version_target',
      status: 'queued',
    });
  });

  it('switches storage layout preview, reorders rules, runs simulator, and gates Replace Existing on library.delete', async () => {
    setUserPermissions(['system.settings', 'library.manage']);
    const wrapper = mount(VersionsSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    // Shared folder preview shown initially
    expect(wrapper.text()).toContain('Dune (2021) - 1080p.mkv');
    expect(wrapper.text()).toContain('4K to 4K Movies');

    // Switch to separate_folders radio and verify preview updates
    const sepRadio = wrapper.find('input[value="separate_folders"]');
    await sepRadio.setValue(true);
    expect(wrapper.text()).toContain('Dune (2021) [4K]/');

    // Reorder rules via Move Down on first rule
    const moveDownBtn = wrapper.find('button[title="Move down"]');
    await moveDownBtn.trigger('click');
    await flushPromises();
    expect(mockReorderRoutingRules).toHaveBeenCalledWith(['2', '1']);

    // Switch to Live Simulator tab and run simulation
    const simTab = wrapper.findAll('button').find((b) => b.text().includes('Live Simulator'));
    expect(simTab).toBeTruthy();
    await simTab!.trigger('click');
    const simForm = wrapper.find('form');
    await simForm.trigger('submit');
    await flushPromises();
    expect(mockEvaluateRouting).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('4K to 4K Movies');
    expect(wrapper.text()).toContain('4K Movies');

    // Switch to Reconcile tab — without library.delete, Replace Existing must NOT appear
    const reconcileTab = wrapper.findAll('button').find((b) => b.text().includes('Reconcile Preview'));
    await reconcileTab!.trigger('click');
    await flushPromises();
    expect(mockPreviewRoutingReconcile).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('Dune');
    expect(wrapper.text()).not.toContain('Replace Existing');

    // Colliding rows are unchecked by default — opt in, click Apply Selected, then confirm modal
    const rowCheckbox = wrapper.find('article input[type="checkbox"]');
    expect(rowCheckbox.exists()).toBe(true);
    await rowCheckbox.setValue(true);
    const applyBtn = wrapper.findAll('button').find((b) => b.text().includes('Apply Selected'));
    await applyBtn!.trigger('click');
    await flushPromises();
    expect(mockApplyRoutingReconcile).toHaveBeenCalledTimes(0);

    const confirmBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Apply Reconciliation'),
    );
    expect(confirmBtn).toBeDefined();
    confirmBtn!.click();
    await flushPromises();
    expect(mockApplyRoutingReconcile).toHaveBeenCalledTimes(1);
  });

  it('MoveTargetModal shows collision options and hides Replace Existing without canDelete', async () => {
    const targetA: VersionTargetDetailResponse = {
      summary: {
        id: '11',
        media_item_id: '50',
        library_id: '1',
        root_folder_id: '10',
        label: 'Standard',
        edition: null,
        folder_path: 'Dune (2021)',
        quality_profile_id: '100',
        monitored: true,
        monitor_preset: 'all',
        monitor_new_items: 'all',
        minimum_availability: 'released',
        use_season_folders: true,
        source_kind: 'manual',
        routing_mode: 'auto',
        routed_by_rule_id: null,
        tag_ids: [],
        file_count: 1,
        total_size_bytes: 5000,
        available_episode_count: 0,
        missing_monitored_count: 0,
        monitored_episode_count: 0,
        cutoff_met: false,
        best_resolution: '1080p',
        best_hdr: null,
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      },
      files: [],
      episodes: [],
      routing_suggestion: null,
    };
    const siblingIn4k: VersionTargetDetailResponse = {
      summary: {
        ...targetA.summary,
        id: '12',
        library_id: '2',
        root_folder_id: '20',
        label: 'Existing 4K',
      },
      files: [],
      episodes: [],
      routing_suggestion: null,
    };

    const wrapper = mount(MoveTargetModal, {
      props: {
        open: true,
        mediaTitle: 'Dune',
        mediaType: 'movie',
        target: targetA,
        allTargets: [targetA, siblingIn4k],
        libraries: sampleLibraries,
        canDelete: false,
      },
      global: {
        plugins: [i18n],
        stubs: { Teleport: true },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Keep Both');
    expect(wrapper.text()).not.toContain('Replace Existing Version');

    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(mockMoveTarget).toHaveBeenCalledWith(
      '11',
      expect.objectContaining({
        dest_library_id: '2',
        collision_action: { action: 'keep_both' },
      }),
    );
  });
});

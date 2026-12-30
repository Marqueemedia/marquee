import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import RoutingRuleFormModal from '@/components/settings/RoutingRuleFormModal.vue';
import DelayProfileFormModal from '@/components/settings/DelayProfileFormModal.vue';
import RetentionRuleEditorModal from '@/components/settings/RetentionRuleEditorModal.vue';
import VirtualLibraryFormModal from '@/components/settings/libraries/VirtualLibraryFormModal.vue';
import type { LibraryResponse, VirtualLibraryResponse } from '@/api/libraries';
import type { DelayProfileResponse, QualityProfileResponse } from '@/api/quality';
import type { RetentionRuleSpec } from '@/api/retention';
import type { RoutingRuleResponse } from '@/api/routing';

const createDelayProfileMock = vi.fn();
const updateDelayProfileMock = vi.fn();
const createVirtualLibraryMock = vi.fn();
const updateVirtualLibraryMock = vi.fn();
const updateRoutingRuleMock = vi.fn();

vi.mock('@/api/routing', async () => {
  const actual = await vi.importActual<typeof import('@/api/routing')>('@/api/routing');
  return {
    ...actual,
    updateRoutingRule: (...args: unknown[]) => updateRoutingRuleMock(...args),
  };
});

vi.mock('@/api/quality', async () => {
  const actual = await vi.importActual<typeof import('@/api/quality')>('@/api/quality');
  return {
    ...actual,
    createDelayProfile: (...args: unknown[]) => createDelayProfileMock(...args),
    updateDelayProfile: (...args: unknown[]) => updateDelayProfileMock(...args),
  };
});

vi.mock('@/api/libraries', async () => {
  const actual = await vi.importActual<typeof import('@/api/libraries')>('@/api/libraries');
  return {
    ...actual,
    createVirtualLibrary: (...args: unknown[]) => createVirtualLibraryMock(...args),
    updateVirtualLibrary: (...args: unknown[]) => updateVirtualLibraryMock(...args),
  };
});

const LIBRARIES: LibraryResponse[] = [
  {
    id: '1',
    name: 'Movies',
    media_type: 'movie',
    enabled: true,
    is_default: true,
    default_quality_profile_id: null,
    default_daily_quality_profile_id: null,
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: false,
    monitor_on_scan: true,
    default_tags: [],
    root_folders: [{ id: '10', library_id: '1', path: '/media/movies', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '2',
    name: 'TV Series',
    media_type: 'series',
    enabled: true,
    is_default: true,
    default_quality_profile_id: null,
    default_daily_quality_profile_id: null,
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    default_tags: [],
    root_folders: [{ id: '20', library_id: '2', path: '/media/tv', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '3',
    name: 'Anime',
    media_type: 'anime',
    enabled: true,
    is_default: true,
    default_quality_profile_id: null,
    default_daily_quality_profile_id: null,
    scan_quality_profile_mode: 'library_default',
    scan_quality_profile_id: null,
    scan_label_mode: 'auto',
    scan_custom_label: null,
    default_monitor_preset: 'all',
    default_minimum_availability: 'released',
    default_use_season_folders: true,
    monitor_on_scan: true,
    default_tags: [],
    root_folders: [{ id: '30', library_id: '3', path: '/media/anime', is_default: true, created_at: '2026-01-01T00:00:00Z' }],
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
];

const PROFILES: QualityProfileResponse[] = [
  {
    id: '101',
    name: 'Movie 4K',
    media_type: 'movie',
    mode: 'simple',
    source: 'manual',
    language: 'en',
    upgrade_allowed: true,
    cutoff_quality: 'WEBDL-2160p',
    min_format_score: 0,
    cutoff_format_score: 0,
    min_upgrade_increment: 1,
    qualities: [],
    format_scores: {},
    simple_config: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '102',
    name: 'Series 1080p',
    media_type: 'series',
    mode: 'simple',
    source: 'manual',
    language: 'en',
    upgrade_allowed: true,
    cutoff_quality: 'WEBDL-1080p',
    min_format_score: 0,
    cutoff_format_score: 0,
    min_upgrade_increment: 1,
    qualities: [],
    format_scores: {},
    simple_config: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '103',
    name: 'Anime Sub',
    media_type: 'anime',
    mode: 'simple',
    source: 'manual',
    language: 'ja',
    upgrade_allowed: true,
    cutoff_quality: 'WEBDL-1080p',
    min_format_score: 0,
    cutoff_format_score: 0,
    min_upgrade_increment: 1,
    qualities: [],
    format_scores: {},
    simple_config: null,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  },
];

describe('Audit Hardening — Context-Aware Settings Modals', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    createDelayProfileMock.mockResolvedValue({ id: '9', name: 'Torrent Only' });
    updateDelayProfileMock.mockResolvedValue({ id: '9', name: 'Torrent Only' });
    createVirtualLibraryMock.mockResolvedValue({ id: '5', name: 'Legacy VL' });
    updateVirtualLibraryMock.mockResolvedValue({ id: '5', name: 'Legacy VL' });
    updateRoutingRuleMock.mockResolvedValue({ id: '7', name: 'Legacy Anime Rule' });
  });

  it('RoutingRuleFormModal preserves legacy cross-episodic quality profiles on hydrate and prunes on media_type change', async () => {
    const legacyAnimeRule: RoutingRuleResponse = {
      id: '7',
      name: 'Legacy Anime Rule',
      enabled: true,
      priority: 1,
      media_type: 'anime',
      target_library_id: '3',
      target_library_name: 'Anime',
      target_root_folder_id: '30',
      target_root_folder_path: '/media/anime',
      default_label: null,
      conditions: {
        tag_ids: [],
        genre_ids: [],
        quality_profile_ids: ['102'], // Legacy series profile on an anime rule
        resolutions: [],
        hdr_mode: 'any',
        hdr_formats: [],
        content_ratings: [],
        original_languages: [],
        edition_regex: null,
      },
      relocate_on_import: false,
      auto_move_on_retag: false,
      import_conflict_policy: 'warn_keep_current',
      apply_to_unified_arr: false,
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };

    const wrapper = mount(RoutingRuleFormModal, {
      props: {
        open: true,
        editing: legacyAnimeRule,
        libraries: LIBRARIES,
        tags: [],
        genres: [],
        profiles: PROFILES,
        saving: false,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Legacy 'Series 1080p' profile remains visible and is not stripped on open.
    expect(wrapper.text()).toContain('Series 1080p');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(updateRoutingRuleMock).toHaveBeenCalledTimes(1);
    expect(updateRoutingRuleMock.mock.calls[0][1].conditions.quality_profile_ids).toEqual(['102']);

    // Switching media_type interactively to 'movie' prunes the incompatible series profile.
    const mediaSelect = wrapper.findAll('select').find((s) =>
      s.findAll('option').some((o) => o.attributes('value') === 'anime'),
    );
    expect(mediaSelect).toBeDefined();
    await mediaSelect!.setValue('movie');
    await flushPromises();
    expect(wrapper.text()).not.toContain('Series 1080p');
  });

  it('DelayProfileFormModal zeroes fallback and disabled-protocol fields when disabling Usenet and detects single-protocol preset on edit', async () => {
    const wrapper = mount(DelayProfileFormModal, {
      props: {
        open: true,
        editing: null,
        tags: [],
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const nameInput = wrapper.find('input[type="text"]');
    await nameInput.setValue('Torrent Only');

    // Uncheck "Enable Usenet" (first protocol checkbox).
    const usenetCheckbox = wrapper
      .findAll('label')
      .find((l) => /usenet/i.test(l.text()))
      ?.find('input[type="checkbox"]');
    expect(usenetCheckbox).toBeDefined();
    await usenetCheckbox!.setValue(false);
    await flushPromises();

    const saveBtn = wrapper.findAll('button').find((b) => /create profile|save/i.test(b.text()));
    expect(saveBtn).toBeDefined();
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(createDelayProfileMock).toHaveBeenCalledTimes(1);
    const payload = createDelayProfileMock.mock.calls[0][0];
    expect(payload.enable_usenet).toBe(false);
    expect(payload.enable_torrent).toBe(true);
    expect(payload.preferred_protocol).toBe('torrent');
    expect(payload.fallback_protocol_delay_mins).toBe(0);
    expect(payload.usenet_delay_mins).toBe(0);
    expect(payload.min_usenet_age_mins).toBe(0);
    expect(payload.torrent_delay_mins).toBe(180);

    // Re-opening the saved Torrent-only profile detects the '180' preset (not 'custom').
    const savedProfile: DelayProfileResponse = {
      id: '9',
      name: 'Torrent Only',
      priority: 10,
      enabled: true,
      is_default: false,
      media_type: 'any',
      enable_usenet: false,
      enable_torrent: true,
      preferred_protocol: 'torrent',
      usenet_delay_mins: 0,
      torrent_delay_mins: 180,
      fallback_protocol_delay_mins: 0,
      min_usenet_age_mins: 0,
      bypass_if_highest_quality: true,
      bypass_if_above_cf_score: null,
      tag_ids: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };
    await wrapper.setProps({ editing: savedProfile });
    await flushPromises();
    const activePresetBtn = wrapper.findAll('button').find((b) => b.classes().includes('border-accent'));
    expect(activePresetBtn?.text()).toContain('3h');
  });

  it('RetentionRuleEditorModal prunes stale sibling library/profile on scopeMediaTypes or sibling library change', async () => {
    const initialRule: RetentionRuleSpec = {
      trigger_mode: 'scheduled',
      trigger_free_gb: null,
      target_free_gb: null,
      grace_days: 14,
      scope: {
        media_types: ['movie'],
        library_ids: ['1'],
        quality_profile_ids: ['101'],
        include_tag_ids: [],
        exclude_tag_ids: [],
      },
      conditions: {
        min_imported_days: 30,
        min_released_days: null,
        min_days_since_last_watch: null,
        size_gb_above: null,
        imdb_rating_below: null,
        was_requested: null,
        watched_by_requester: null,
        unwatched_only: false,
        exclude_on_watchlist: true,
        series_ended_only: false,
        series_abandoned_days: null,
      },
      action_kind: 'downgrade_to_sibling',
      keep_unmonitored_target: false,
      action_config: {
        keep_newest_episodes: null,
        ensure_sibling_library_id: '1',
        ensure_sibling_profile_id: '101',
      },
      add_import_exclusion: false,
      respect_active_seeding: true,
    };

    const wrapper = mount(RetentionRuleEditorModal, {
      props: {
        open: true,
        editingId: 1,
        initialName: 'Downgrade 4K Movies',
        initialEnabled: true,
        initialDryRun: true,
        initialPriority: 10,
        initialRule,
        libraries: LIBRARIES,
        profiles: PROFILES,
        tags: [],
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Switch scope from Movies to TV Series (click TV Series, unclick Movies).
    const tvChip = wrapper.findAll('button').find((b) => b.text().trim() === 'TV Series');
    const movieChip = wrapper.findAll('button').find((b) => b.text().trim() === 'Movies');
    await tvChip!.trigger('click');
    await movieChip!.trigger('click');
    await flushPromises();

    await wrapper.find('form').trigger('submit');
    await flushPromises();

    const emitted = wrapper.emitted('save');
    expect(emitted).toBeTruthy();
    const body = emitted![0][0] as {
      rule: { action_config: { ensure_sibling_library_id: string | null; ensure_sibling_profile_id: string | null } };
    };
    expect(body.rule.action_config.ensure_sibling_library_id).toBeNull();
    expect(body.rule.action_config.ensure_sibling_profile_id).toBeNull();
  });

  it('VirtualLibraryFormModal displays legacy cross-type selections on edit and prunes them when media_type changes', async () => {
    const legacyVl: VirtualLibraryResponse = {
      id: '5',
      name: 'Legacy Anime Shelf',
      media_type: 'anime',
      enabled: true,
      rules: {
        library_ids: ['1'], // Legacy movie library on an anime virtual library
        quality_profile_ids: ['102'], // Legacy series profile on an anime virtual library
        tag_ids: [],
        genre_ids: [],
        resolutions: [],
        hdr_formats: [],
        content_ratings: [],
        status: 'released', // Legacy movie-scoped status on an anime virtual library
        monitored: null,
        has_file: null,
        cutoff_met: null,
        year_min: null,
        year_max: null,
        search: null,
      },
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };

    const wrapper = mount(VirtualLibraryFormModal, {
      props: {
        open: true,
        editing: legacyVl,
        libraries: LIBRARIES,
        profiles: PROFILES,
        tags: [],
        genres: [],
        canManage: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    // Legacy selections remain visible in the modal so the user can see and uncheck them.
    expect(wrapper.text()).toContain('Movies');
    expect(wrapper.text()).toContain('Series 1080p');
    const statusSelect = wrapper.findAll('select').find((s) =>
      s.findAll('option').some((o) => o.attributes('value') === 'continuing'),
    );
    expect(statusSelect).toBeDefined();
    expect((statusSelect!.element as HTMLSelectElement).value).toBe('released');

    // Switching media_type interactively to 'movie' prunes the incompatible 'Series 1080p' profile
    // while keeping 'Movies' library and 'released' status.
    const mediaSelect = wrapper.findAll('select').find((s) =>
      s.findAll('option').some((o) => o.attributes('value') === 'anime'),
    );
    await mediaSelect!.setValue('movie');
    await flushPromises();

    expect(wrapper.text()).not.toContain('Series 1080p');
    expect(wrapper.text()).toContain('Movies');
  });
});

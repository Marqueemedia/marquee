import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { i18n } from '@/i18n';
import { applyAutoLabels, type DraftVersionTarget } from '@/components/media/add-media/addMediaRoutingHelpers';
import QualityProfileEditor from '@/components/quality/QualityProfileEditor.vue';
import CreateProfileModal from '@/components/quality/editor/CreateProfileModal.vue';
import FileSizeLimitsTab from '@/components/quality/FileSizeLimitsTab.vue';
import { TIER_META } from '@/components/quality/size-limits/tierMeta';
import { CONDITION_TYPE_OPTIONS } from '@/lib/quality';
import {
  catalogSizeStrategies,
  catalogStages,
  detectActiveSizeStrategy,
  profileTargetLabel,
  resetSimpleCatalogCacheForTests,
  toDraft,
} from '@/components/quality/editor/presets';
import type {
  CustomFormatResponse,
  QualityDefinitionResponse,
  QualityProfileResponse,
  SimpleCatalog,
  SimulationResponse,
} from '@/api/quality';

const mockSimulate = vi.fn<() => Promise<SimulationResponse>>();
const mockUpdateProfile = vi.fn();
const mockDeleteProfile = vi.fn();
const mockCreateProfile = vi.fn();
const mockGetBadGroups = vi.fn();
const mockListAnimePresets = vi.fn();
const mockGetSimpleCatalog = vi.fn();

vi.mock('@/api/quality', () => ({
  simulateQualityProfile: (...args: unknown[]) => mockSimulate(...(args as [])),
  updateQualityProfile: (...args: unknown[]) => mockUpdateProfile(...args),
  deleteQualityProfile: (...args: unknown[]) => mockDeleteProfile(...args),
  createQualityProfile: (...args: unknown[]) => mockCreateProfile(...args),
  applyQualitySizePreset: vi.fn().mockResolvedValue([]),
  updateQualityDefinition: vi.fn(),
  getBadGroupsFeed: (...args: unknown[]) => mockGetBadGroups(...args),
  refreshBadGroupsFeed: vi.fn().mockResolvedValue({
    source: 'trash',
    custom_url: null,
    groups: ['YTS', 'MeGusta'],
    last_synced_at: null,
    last_error: null,
  }),
  updateBadGroupsFeed: vi.fn().mockResolvedValue({
    source: 'trash',
    custom_url: null,
    groups: ['YTS', 'MeGusta'],
    last_synced_at: null,
    last_error: null,
  }),
  listAnimePresets: (...args: unknown[]) => mockListAnimePresets(...args),
  getSimpleCatalog: (...args: unknown[]) => mockGetSimpleCatalog(...args),
  createCustomFormat: vi.fn(),
  updateCustomFormat: vi.fn(),
}));

const sampleSimulation: SimulationResponse = {
  effective_cutoff_format_score: 0,
  summary: {
    narrative: 'Grabs 1080p WEB-DL and upgrades to 1080p Blu-ray.',
    will_download: ['1080p WEB-DL', '1080p Blu-ray'],
    will_block: ['CAM / Workprint'],
    upgrade_story: 'Upgrades up to 1080p Blu-ray.',
  },
  releases: [
    {
      label: '1080p Blu-ray (FLUX)',
      raw_title: 'Dune.Part.Two.2024.1080p.BluRay.x264-FLUX',
      size_gb: 11.2,
      quality: 'Bluray-1080p',
      quality_label: '1080p Blu-ray',
      accepted: true,
      meets_cutoff: true,
      rejection_reasons: [],
      custom_format_score: 1200,
      matched_formats: [{ id: 'cf-1', name: 'Prefer H.264', score: 1200 }],
      rank: 1,
      is_best_pick: true,
    },
    {
      label: '1080p WEB-DL (Amazon)',
      raw_title: 'Dune.Part.Two.2024.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb',
      size_gb: 9.2,
      quality: 'WEBDL-1080p',
      quality_label: '1080p WEB-DL',
      accepted: true,
      meets_cutoff: false,
      rejection_reasons: [],
      custom_format_score: 200,
      matched_formats: [],
      rank: 2,
      is_best_pick: false,
    },
    {
      label: 'CAM / Workprint',
      raw_title: 'Dune.Part.Two.2024.HDCAM.x264-COLLECTiVE',
      size_gb: 1.3,
      quality: 'CAM',
      quality_label: 'CAM / Workprint',
      accepted: false,
      meets_cutoff: false,
      rejection_reasons: ['Quality CAM is disabled'],
      custom_format_score: 0,
      matched_formats: [],
      rank: null,
      is_best_pick: false,
    },
  ],
};

function makeSimpleProfile(overrides: Partial<QualityProfileResponse> = {}): QualityProfileResponse {
  return {
    id: 'prof-simple-1',
    name: '1080p Living Room',
    media_type: 'movie',
    language: 'any',
    mode: 'simple',
    source: 'marquee',
    upgrade_allowed: true,
    cutoff_quality: 'Bluray-1080p',
    min_format_score: 0,
    cutoff_format_score: 500,
    min_upgrade_increment: 1,
    qualities: [
      { name: 'WEBDL-1080p', allowed: true, group: null, min_mb_per_min: null, max_mb_per_min: null },
      { name: 'WEBRip-1080p', allowed: false, group: null, min_mb_per_min: null, max_mb_per_min: null },
      { name: 'Bluray-1080p', allowed: true, group: null, min_mb_per_min: null, max_mb_per_min: null },
    ],
    format_scores: {},
    simple_config: {
      codec: 'any',
      prefer_hdr: true,
      avoid_incompatible: true,
      prefer_surround: true,
      language: 'english_prefer',
      block_junk: true,
      block_known_bad_groups: true,
      avoid_groups: [],
      prefer_groups: [],
      prefer_seadex: false,
      anime_preset: null,
    },
    ...overrides,
  } as QualityProfileResponse;
}

function makeAdvancedProfile(overrides: Partial<QualityProfileResponse> = {}): QualityProfileResponse {
  return {
    id: 'prof-adv-1',
    name: 'TRaSH Remux 2160p',
    media_type: 'movie',
    mode: 'advanced',
    source: 'trash',
    upgrade_allowed: true,
    cutoff_quality: 'Remux-2160p',
    min_format_score: 0,
    cutoff_format_score: 10000,
    min_upgrade_increment: 1,
    qualities: [
      { name: 'Bluray-2160p', allowed: false, group: null, min_mb_per_min: null, max_mb_per_min: null },
      { name: 'Remux-2160p', allowed: true, group: null, min_mb_per_min: null, max_mb_per_min: null },
    ],
    format_scores: { 'cf-1': 0 },
    simple_config: null,
    ...overrides,
  } as QualityProfileResponse;
}

const sampleFormats: CustomFormatResponse[] = [
  {
    id: 'cf-1',
    name: 'DV HDR10',
    description: 'Dolby Vision with HDR10 fallback',
    category: 'video_hdr',
    source: 'trash',
    include_when_renaming: false,
    conditions: [
      { name: 'DV', condition_type: 'hdr', pattern: 'DV', negate: false, required: true },
    ],
    compile_warnings: [
      { source: 'custom_format:DV HDR10', pattern: '[invalid', error: 'unclosed group' },
    ],
  } as CustomFormatResponse,
];

const sampleSimpleCatalog: SimpleCatalog = {
  version: 2,
  daily_tv_stages: [],
  compact_safe_groups: [],
  supported_languages: ['English', 'Japanese', 'Spanish'],
  movie_stages: [
    {
      id: 'cam',
      label: 'CAM / Workprint',
      short_label: 'CAM / WP',
      hint: 'Rough theater / workprint rips',
      canonical: 'CAM',
      tiers: ['CAM'],
      group: null,
    },
    {
      id: '720p',
      label: '720p HD',
      short_label: '720p',
      hint: '720p WEB / Blu-ray',
      canonical: 'WEBDL-720p',
      tiers: ['Bluray-720p', 'WEBDL-720p', 'WEBRip-720p'],
      group: '720p HD',
    },
    {
      id: '1080p_web',
      label: '1080p WEB-DL',
      short_label: '1080p WEB',
      hint: 'Streaming release',
      canonical: 'WEBDL-1080p',
      tiers: ['WEBDL-1080p', 'WEBRip-1080p'],
      group: 'WEB 1080p',
    },
    {
      id: '1080p_bluray',
      label: '1080p Blu-ray',
      short_label: '1080p Disc',
      hint: 'Physical disc encode & remux',
      canonical: 'Bluray-1080p',
      tiers: ['Remux-1080p', 'Bluray-1080p'],
      group: 'Bluray 1080p',
    },
  ],
  tv_stages: [
    {
      id: '1080p_hdtv',
      label: '1080p HDTV',
      short_label: '1080p TV',
      hint: 'Air-night 1080p broadcast',
      canonical: 'HDTV-1080p',
      tiers: ['HDTV-1080p'],
      group: null,
    },
    {
      id: '1080p_web',
      label: '1080p WEB-DL',
      short_label: '1080p WEB',
      hint: 'Clean streaming episode',
      canonical: 'WEBDL-1080p',
      tiers: ['WEBDL-1080p', 'WEBRip-1080p'],
      group: 'WEB 1080p',
    },
    {
      id: '1080p_bluray',
      label: '1080p Blu-ray',
      short_label: '1080p Disc',
      hint: 'Season boxset Blu-ray upgrade',
      canonical: 'Bluray-1080p',
      tiers: ['Remux-1080p', 'Bluray-1080p'],
      group: 'Bluray 1080p',
    },
  ],
  movie_presets: [
    {
      id: 'movie_1080p',
      label: '1080p Only',
      desc: '1080p WEB → 1080p Disc',
      start_stage: '1080p_web',
      target_stage: '1080p_bluray',
    },
  ],
  tv_presets: [
    {
      id: 'tv_airnight',
      label: 'Air-Night Fast',
      desc: '1080p HDTV → 1080p WEB',
      start_stage: '1080p_hdtv',
      target_stage: '1080p_web',
    },
  ],
  quick_fill_templates: [
    { name: '1080p Movies', media: 'movie', preset: 'movie_1080p' },
    { name: 'Anime Dual Audio', media: 'anime', preset: 'dual_audio' },
  ],
  anime_presets: [
    {
      id: 'subbed_fast',
      name: 'Anime — Subbed Fast (Weekly)',
      description: 'Weekly simulcast subbed groups.',
      recommended_cutoff: 'WEBDL-1080p',
      start_stage: '1080p_web',
      target_stage: '1080p_web',
      config: {
        enabled: true,
        archetype: 'anime_series',
        size_strategy: 'balanced',
        include_remux: false,
        preference_upgrade_mode: 'tiebreak_only',
        codec: 'h265',
        hdr_mode: 'neutral',
        block_av1: true,
        audio_mode: 'any',
        primary_language: 'English',
        foreign_audio_policy: 'original_with_subs',
        edition_preference: 'any',
        block_junk: true,
        block_known_bad_groups: true,
        avoid_groups: [],
        prefer_groups: ['SubsPlease', 'Erai-raws'],
        anime_preset: 'subbed_fast',
        prefer_seadex: false,
      },
    },
    {
      id: 'dual_audio',
      name: 'Anime — Subbed → Dual Audio Upgrade',
      description: 'Upgrades to Dual Audio / Blu-ray.',
      recommended_cutoff: 'Bluray-1080p',
      start_stage: '1080p_web',
      target_stage: '1080p_bluray',
      config: {
        enabled: true,
        archetype: 'anime_series',
        size_strategy: 'trash',
        include_remux: false,
        preference_upgrade_mode: 'major_improvements',
        codec: 'h265',
        hdr_mode: 'neutral',
        block_av1: true,
        audio_mode: 'any',
        primary_language: 'English',
        foreign_audio_policy: 'prefer_primary_dub',
        edition_preference: 'any',
        block_junk: true,
        block_known_bad_groups: true,
        avoid_groups: [],
        prefer_groups: ['SubsPlease', 'Erai-raws'],
        anime_preset: 'dual_audio',
        prefer_seadex: true,
      },
    },
    {
      id: 'archival_bd',
      name: 'Anime — Archival / SeaDex Best',
      description: 'SeaDex Best Blu-ray releases.',
      recommended_cutoff: 'Bluray-1080p',
      start_stage: '1080p_web',
      target_stage: '1080p_bluray',
      config: {
        enabled: true,
        archetype: 'anime_series',
        size_strategy: 'trash',
        include_remux: true,
        preference_upgrade_mode: 'major_improvements',
        codec: 'h265',
        hdr_mode: 'neutral',
        block_av1: true,
        audio_mode: 'home_theater_lossless',
        primary_language: 'English',
        foreign_audio_policy: 'original_with_subs',
        edition_preference: 'any',
        block_junk: true,
        block_known_bad_groups: true,
        avoid_groups: [],
        prefer_groups: [],
        anime_preset: 'archival_bd',
        prefer_seadex: true,
      },
    },
  ],
  size_strategies: [
    {
      key: 'compact',
      name: 'Compact',
      badge: 'Space Saver',
      tagline: 'Tighter ceilings tuned for smaller NAS pools.',
      tiers: [
        { name: 'Remux-2160p', min_mb_per_min: 150.0, max_mb_per_min: 400.0 },
        { name: 'Bluray-2160p', min_mb_per_min: 40.0, max_mb_per_min: 160.0 },
        { name: 'WEBDL-2160p', min_mb_per_min: 20.0, max_mb_per_min: 110.0 },
        { name: 'WEBRip-2160p', min_mb_per_min: 18.0, max_mb_per_min: 100.0 },
        { name: 'Remux-1080p', min_mb_per_min: 70.0, max_mb_per_min: 180.0 },
        { name: 'Bluray-1080p', min_mb_per_min: 15.0, max_mb_per_min: 85.0 },
        { name: 'WEBDL-1080p', min_mb_per_min: 8.0, max_mb_per_min: 55.0 },
        { name: 'WEBRip-1080p', min_mb_per_min: 8.0, max_mb_per_min: 45.0 },
        { name: 'Bluray-720p', min_mb_per_min: 10.0, max_mb_per_min: 45.0 },
        { name: 'WEBDL-720p', min_mb_per_min: 6.0, max_mb_per_min: 35.0 },
        { name: 'WEBRip-720p', min_mb_per_min: 6.0, max_mb_per_min: 30.0 },
        { name: 'HDTV-1080p', min_mb_per_min: 8.0, max_mb_per_min: 50.0 },
        { name: 'HDTV-720p', min_mb_per_min: 5.0, max_mb_per_min: 30.0 },
        { name: 'SD', min_mb_per_min: 1.5, max_mb_per_min: 20.0 },
        { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: 25.0 },
        { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: 20.0 },
      ],
      tiers_by_scope: {
        movie: [
          { name: 'Remux-2160p', min_mb_per_min: 150.0, max_mb_per_min: 400.0 },
          { name: 'Bluray-2160p', min_mb_per_min: 40.0, max_mb_per_min: 160.0 },
          { name: 'WEBDL-2160p', min_mb_per_min: 20.0, max_mb_per_min: 110.0 },
          { name: 'WEBRip-2160p', min_mb_per_min: 18.0, max_mb_per_min: 100.0 },
          { name: 'Remux-1080p', min_mb_per_min: 70.0, max_mb_per_min: 180.0 },
          { name: 'Bluray-1080p', min_mb_per_min: 15.0, max_mb_per_min: 85.0 },
          { name: 'WEBDL-1080p', min_mb_per_min: 8.0, max_mb_per_min: 55.0 },
          { name: 'WEBRip-1080p', min_mb_per_min: 8.0, max_mb_per_min: 45.0 },
          { name: 'Bluray-720p', min_mb_per_min: 10.0, max_mb_per_min: 45.0 },
          { name: 'WEBDL-720p', min_mb_per_min: 6.0, max_mb_per_min: 35.0 },
          { name: 'WEBRip-720p', min_mb_per_min: 6.0, max_mb_per_min: 30.0 },
          { name: 'HDTV-1080p', min_mb_per_min: 8.0, max_mb_per_min: 50.0 },
          { name: 'HDTV-720p', min_mb_per_min: 5.0, max_mb_per_min: 30.0 },
          { name: 'SD', min_mb_per_min: 1.5, max_mb_per_min: 20.0 },
          { name: 'Telesync', min_mb_per_min: 0.5, max_mb_per_min: 25.0 },
          { name: 'CAM', min_mb_per_min: 0.5, max_mb_per_min: 20.0 },
        ],
        tv_weekly: [],
        tv_daily: [],
        anime: [],
      },
    },
  ],
};

const sampleStrategies = catalogSizeStrategies(sampleSimpleCatalog);
const sampleMovieStages = catalogStages(sampleSimpleCatalog, 'movie');

const compactAllDefinitions: QualityDefinitionResponse[] = sampleStrategies
  .find((p) => p.key === 'compact')!
  .tiers.map((t, i) => ({
    id: String(i + 1),
    media_type: 'movie',
    quality_name: t.name,
    title: t.name,
    min_mb_per_min: t.min_mb_per_min,
    preferred_mb_per_min: null,
    max_mb_per_min: t.max_mb_per_min,
  }));

describe('QualityProfileEditor presets helpers', () => {
  it('preserves DB-owned per-tier allowed flags in simple mode toDraft without forcing siblings', () => {
    const draft = toDraft(makeSimpleProfile(), sampleMovieStages);
    const webdl = draft.qualities.find((q) => q.name === 'WEBDL-1080p');
    const webrip = draft.qualities.find((q) => q.name === 'WEBRip-1080p');
    expect(webdl?.group).toBe('WEB 1080p');
    expect(webrip?.group).toBe('WEB 1080p');
    expect(webdl?.allowed).toBe(true);
    expect(webrip?.allowed).toBe(false);
  });

  it('reconciles stale HDTV-720p group and keeps canonical order in simple mode toDraft so 720p HD stays contiguous', () => {
    const legacyMovie = makeSimpleProfile({
      qualities: [
        { name: 'Bluray-720p', allowed: true, group: '720p HD', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBDL-720p', allowed: true, group: '720p HD', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'HDTV-1080p', allowed: false, group: null, min_mb_per_min: null, max_mb_per_min: null },
        { name: 'HDTV-720p', allowed: false, group: '720p HD', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'SD', allowed: false, group: null, min_mb_per_min: null, max_mb_per_min: null },
      ],
    });
    const draft = toDraft(legacyMovie, sampleMovieStages);
    const hdtv720 = draft.qualities.find((q) => q.name === 'HDTV-720p');
    expect(hdtv720?.group).toBeNull();

    // All 720p HD members (including newly-filled WEBRip-720p) must be contiguous
    const hdIndices = draft.qualities
      .map((q, idx) => (q.group === '720p HD' ? idx : -1))
      .filter((idx) => idx >= 0);
    expect(hdIndices.length).toBe(3);
    expect(hdIndices[2] - hdIndices[0]).toBe(2);
  });

  it('excludes HDTV-720p from Movie 720p HD stage and checks all 16 tiers in detectActiveSizeStrategy', () => {
    const movie720 = sampleMovieStages.find((s) => s.id === '720p');
    expect(movie720?.tiers).not.toContain('HDTV-720p');

    expect(detectActiveSizeStrategy(compactAllDefinitions, sampleStrategies)).toBe('compact');
    // Modifying even CAM (tier #16) must flip detection to 'custom'
    const modifiedCam = compactAllDefinitions.map((d) =>
      d.quality_name === 'CAM' ? { ...d, max_mb_per_min: 99 } : d,
    );
    expect(detectActiveSizeStrategy(modifiedCam, sampleStrategies)).toBe('custom');
  });

  it('exposes all 14 ConditionKind options and includes Telesync and CAM in TIER_META', () => {
    expect(CONDITION_TYPE_OPTIONS).toHaveLength(16);
    const values = CONDITION_TYPE_OPTIONS.map((o) => o.value);
    expect(values).toEqual(
      expect.arrayContaining([
        'quality_modifier',
        'language',
        'language_except',
        'release_type',
        'size',
        'indexer_flag',
      ]),
    );
    const metaIds = TIER_META.map((m) => m.id);
    expect(metaIds).toEqual(expect.arrayContaining(['Telesync', 'CAM']));
  });

  it('formats profileTargetLabel from cutoff_quality', () => {
    expect(profileTargetLabel(makeSimpleProfile())).toBe('Target: 1080p Blu-ray');
    expect(profileTargetLabel(makeAdvancedProfile())).toBe('Target: 4K Remux');
  });
});

describe('QualityProfileEditor component', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetSimpleCatalogCacheForTests();
    mockSimulate.mockResolvedValue(sampleSimulation);
    mockUpdateProfile.mockResolvedValue({});
    mockCreateProfile.mockResolvedValue({ id: 'prof-new', name: 'New Anime' });
    mockGetBadGroups.mockResolvedValue({
      source: 'trash',
      custom_url: null,
      groups: ['YTS', 'MeGusta'],
      last_synced_at: null,
      last_error: null,
    });
    mockListAnimePresets.mockResolvedValue(sampleSimpleCatalog.anime_presets);
    mockGetSimpleCatalog.mockResolvedValue(sampleSimpleCatalog);
  });

  it('prevents disabling the last allowed stage in simple mode, badges global controls, and forces cutoff_format_score=0 on save', async () => {
    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'simple',
        profiles: [makeSimpleProfile()],
        formats: sampleFormats,
        definitions: compactAllDefinitions,
      },
    });
    await flushPromises();

    expect(mockSimulate).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('FILE SIZE TARGET');
    expect(wrapper.text()).toContain('THIS PROFILE ONLY');

    // Disable 1080p Disc (the current target) -> cutoff falls back to 1080p WEB
    const blurayBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('1080p Disc') && b.text().includes('TARGET'));
    expect(blurayBtn).toBeDefined();
    await blurayBtn!.trigger('click');

    // Attempt to disable the last remaining allowed stage (1080p WEB) -> must remain allowed
    const webBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('1080p WEB') && b.text().includes('ONLY'));
    expect(webBtn).toBeDefined();
    await webBtn!.trigger('click');
    expect(webBtn!.text()).toContain('ONLY');

    // Save profile -> simple mode forces cutoff_format_score: 0 and preserves WEBRip-1080p=false
    const defaultLabelInput = wrapper.find('input[aria-label="Default version label"]');
    expect(defaultLabelInput.exists()).toBe(true);
    await defaultLabelInput.setValue('1080p Living');
    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    expect(saveBtn).toBeDefined();
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(1);
    const [id, payload] = mockUpdateProfile.mock.calls[0];
    expect(id).toBe('prof-simple-1');
    expect(payload.default_label).toBe('1080p Living');
    expect(payload.cutoff_format_score).toBe(0);
    expect(payload.cutoff_quality).toBe('WEBDL-1080p');
    expect(payload.simple_config).toBeTruthy();
    const savedWebrip = payload.qualities.find((q: { name: string }) => q.name === 'WEBRip-1080p');
    expect(savedWebrip.allowed).toBe(false);
  });

  it('supports clearing and re-applying anime presets while keeping Simple Mode media type locked', async () => {
    const animeProfile = makeSimpleProfile({
      id: 'prof-anime-1',
      media_type: 'anime',
      qualities: [
        { name: 'HDTV-1080p', allowed: true, group: null, min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBDL-1080p', allowed: true, group: 'WEB 1080p', min_mb_per_min: null, max_mb_per_min: null },
      ],
      cutoff_quality: 'WEBDL-1080p',
      simple_config: {
        ...sampleSimpleCatalog.anime_presets[1].config,
      },
    });
    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'simple',
        profiles: [animeProfile],
        formats: sampleFormats,
        definitions: compactAllDefinitions,
      },
    });
    await flushPromises();

    // Simple Mode 2.0 locks media_type mid-edit instead of offering a destructive dropdown
    expect(wrapper.find('select[aria-label="Media type"]').exists()).toBe(false);

    // Clicking "Clear anime preset" clears anime_preset back to null
    const clearBtn = wrapper.findAll('button').find((b) => b.text().includes('Clear anime preset'));
    expect(clearBtn).toBeDefined();
    await clearBtn!.trigger('click');
    expect(wrapper.findAll('button').some((b) => b.text().includes('Clear anime preset'))).toBe(false);

    // Re-apply Dual Audio Upgrade preset and opt in to Include Remux before saving
    const dualBtn = wrapper.findAll('button').find((b) => b.text().includes('Dual Audio Upgrade'));
    expect(dualBtn).toBeDefined();
    await dualBtn!.trigger('click');

    const remuxLabel = wrapper.findAll('label').find((l) => l.text().includes('Include Remux'));
    expect(remuxLabel).toBeDefined();
    await remuxLabel!.find('input[type="checkbox"]').setValue(true);

    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    await saveBtn!.trigger('click');
    await flushPromises();

    const [, payload] = mockUpdateProfile.mock.calls[0];
    expect(payload.media_type).toBe('anime');
    expect(payload.simple_config.anime_preset).toBe(sampleSimpleCatalog.anime_presets[1].id);
    expect(payload.simple_config.include_remux).toBe(true);
    wrapper.unmount();

    // Advanced Mode retains the Media type switcher dropdown
    const advWrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'advanced',
        profiles: [makeAdvancedProfile()],
        formats: sampleFormats,
        definitions: compactAllDefinitions,
      },
    });
    await flushPromises();
    expect(advWrapper.find('select[aria-label="Media type"]').exists()).toBe(true);
    advWrapper.unmount();
  });

  it('defaults Advanced Mode to raw scores, supports group TARGET badge, tier reordering, compile warnings, and non-destructive stance clicks', async () => {
    const groupProfile = makeAdvancedProfile({
      cutoff_quality: 'WEB 1080p',
      qualities: [
        { name: 'Remux-2160p', allowed: true, group: null, min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBDL-1080p', allowed: true, group: 'WEB 1080p', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBRip-1080p', allowed: true, group: 'WEB 1080p', min_mb_per_min: null, max_mb_per_min: null },
      ],
      format_scores: { 'cf-1': 1500 },
    });

    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'advanced',
        profiles: [groupProfile],
        formats: sampleFormats,
        definitions: compactAllDefinitions,
      },
    });
    await flushPromises();

    // Group cutoff 'WEB 1080p' displays TARGET badge on grouped tiers & warning badge on CF
    expect(wrapper.text()).toContain('TARGET');
    expect(wrapper.text()).toContain('1 warning');

    // Default showRawScores = true exposes exact numeric input with precision score 1500
    const scoreInput = wrapper.find('input[aria-label^="Score for "]');
    expect(scoreInput.exists()).toBe(true);
    expect((scoreInput.element as HTMLInputElement).value).toBe('1500');

    // Toggle off Show Raw Scores -> clicking already-active "Top Priority" must NOT overwrite 1500 -> 1800
    const rawCheckbox = wrapper
      .findAll('label')
      .find((l) => l.text().includes('Show Raw Scores'))!
      .find('input[type="checkbox"]');
    await rawCheckbox.setValue(false);

    const topPickBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Top Priority');
    expect(topPickBtn).toBeDefined();
    await topPickBtn!.trigger('click');

    // Reorder tier: move WEBDL-1080p up
    const moveUpBtn = wrapper.find('button[aria-label="Move WEBDL-1080p up"]');
    expect(moveUpBtn.exists()).toBe(true);
    await moveUpBtn.trigger('click');

    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(1);
    const [, payload] = mockUpdateProfile.mock.calls[0];
    expect(payload.simple_config).toBeNull();
    expect(payload.format_scores['cf-1']).toBe(1500);
    expect(payload.qualities[0].name).toBe('WEBDL-1080p');
  });

  it('shows curated Anime presets in CreateProfileModal when media_type is anime', async () => {
    const wrapper = mount(CreateProfileModal, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
      props: { open: true, mode: 'simple' },
    });
    await flushPromises();

    const nameInput = wrapper.find('input[placeholder*="4K Living Room"]');
    await nameInput.setValue('My Anime');
    const selects = wrapper.findAll('select');
    await selects[0].setValue('anime');
    await flushPromises();

    // Starting preset select should offer the 3 curated anime presets
    const presetTexts = wrapper.findAll('select')[1].findAll('option').map((o) => o.text());
    expect(presetTexts.join(' | ')).toContain('Subbed Fast');
    expect(presetTexts.join(' | ')).toContain('Dual Audio');
    expect(presetTexts.join(' | ')).toContain('Archival');

    await wrapper.findAll('select')[1].setValue('dual_audio');
    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(mockCreateProfile).toHaveBeenCalledTimes(1);
    const createdPayload = mockCreateProfile.mock.calls[0][0];
    expect(createdPayload.media_type).toBe('anime');
    expect(createdPayload.simple_config.anime_preset).toBe('dual_audio');
    expect(createdPayload.simple_config.prefer_seadex).toBe(true);
  });

  it('re-detects activePreset inside FileSizeLimitsTab discardCustomChanges', async () => {
    const wrapper = mount(FileSizeLimitsTab, {
      global: { plugins: [i18n] },
      props: { definitions: compactAllDefinitions },
    });
    await flushPromises();

    // Modify exact min -> becomes dirty and activePreset becomes 'custom'
    const customBtn = wrapper.findAll('button').find((b) => b.text().includes('Custom'));
    expect(customBtn).toBeDefined();
    await customBtn!.trigger('click');

    const minInputs = wrapper.findAll('input[type="number"]');
    await minInputs[0].setValue('99');
    await minInputs[0].trigger('input');

    // Discard restores activePreset back to 'Compact' (detected from props.definitions)
    const discardBtn = wrapper.findAll('button').find((b) => b.text().includes('Discard'));
    expect(discardBtn).toBeDefined();
    await discardBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Compact');
  });

  it('auto-heals stale disallowed cutoff on load, snaps cutoff on sub-tier uncheck, and renders 3-state simulator verdicts', async () => {
    const staleProfile = makeSimpleProfile({
      id: 'prof-stale-1',
      name: '1080p Movies',
      cutoff_quality: 'Bluray-1080p',
      qualities: [
        { name: 'Bluray-1080p', allowed: false, group: 'Bluray 1080p', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBDL-1080p', allowed: true, group: 'WEB 1080p', min_mb_per_min: null, max_mb_per_min: null },
        { name: 'WEBRip-1080p', allowed: true, group: 'WEB 1080p', min_mb_per_min: null, max_mb_per_min: null },
      ],
    });

    // profileTargetLabel also falls back to allowed cutoff instead of stale disallowed Bluray-1080p
    expect(profileTargetLabel(staleProfile)).toBe('Target: 1080p WEB-DL');

    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'simple',
        profiles: [staleProfile],
        formats: sampleFormats,
        definitions: compactAllDefinitions,
      },
    });
    await flushPromises();

    // LiveReleaseSimulator renders Cutoff Met, OK · Upgrade, and NO badges
    expect(wrapper.text()).toContain('Cutoff Met');
    expect(wrapper.text()).toContain('OK · Upgrade');
    expect(wrapper.text()).toContain('NO');

    // Auto-healed cutoff marks profile dirty so user can immediately save healed cutoff_quality
    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    expect(saveBtn).toBeDefined();
    expect(saveBtn!.attributes('disabled')).toBeUndefined();
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(1);
    const [, healedPayload] = mockUpdateProfile.mock.calls[0];
    expect(healedPayload.cutoff_quality).toBe('WEBDL-1080p');

    // Now test unchecking WEBDL-1080p sub-tier snaps cutoff to sibling WEBRip-1080p
    const webdlCheckbox = wrapper.find('input[aria-label="Allow WEBDL-1080p"]');
    expect(webdlCheckbox.exists()).toBe(true);
    await webdlCheckbox.trigger('change');
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(2);
    const [, siblingPayload] = mockUpdateProfile.mock.calls[1];
    expect(siblingPayload.cutoff_quality).toBe('WEBRip-1080p');
    expect(mockSimulate).toHaveBeenCalledWith(
      expect.objectContaining({
        runtime_mins: null,
      }),
    );
  });

  it('prefers profile default_label in applyAutoLabels while letting explicit rule and targeting win', () => {
    const baseDraft = (overrides: Partial<DraftVersionTarget> = {}): DraftVersionTarget => ({
      key: 'd1',
      libraryId: '1',
      rootFolderId: '10',
      profileId: 'p-4k',
      profileTouched: false,
      dailyDefaultApplied: false,
      label: 'Default',
      labelTouched: false,
      edition: '',
      preferredLanguage: '',
      monitored: true,
      monitorPreset: 'all',
      monitorNewItems: 'all',
      minimumAvailability: 'released',
      useSeasonFolders: false,
      tagIds: [],
      tagsTouched: false,
      folderPath: 'Dune (2021)',
      folderPathTouched: false,
      routingMode: 'auto',
      routingOverridden: false,
      routingEval: null,
      evaluatingRouting: false,
      created: false,
      showAdvanced: false,
      ...overrides,
    });

    const ctx = {
      existingTargets: [],
      existingLibraryIds: [],
      defaultLabelFromLibrary: true,
      libraryById: () => ({ id: '1', name: 'Main Movies Library' } as never),
      profileNameFor: () => 'Movies — 4K HDR (Long)',
      profileDefaultLabelFor: (id: string) => (id === 'p-4k' ? '4K HDR' : ''),
    };

    // 1. Profile default_label beats library fallback & Default
    const d1 = baseDraft({
      routingEval: {
        evaluation: { matched_rule_id: 'r1', target_library_id: '1', default_label: null },
        resolved_label: 'Main Movies Library',
      } as never,
    });
    applyAutoLabels([d1], ctx);
    expect(d1.label).toBe('4K HDR');

    // 2. Explicit routing rule default_label overrides profile default_label
    const d2 = baseDraft({
      routingEval: {
        evaluation: { matched_rule_id: 'r1', target_library_id: '1', default_label: 'Kids 4K' },
        resolved_label: 'Kids 4K',
      } as never,
    });
    applyAutoLabels([d2], ctx);
    expect(d2.label).toBe('Kids 4K');

    // 3. Edition targeting wins over both
    const d3 = baseDraft({
      edition: "Director's Cut",
      routingEval: {
        evaluation: { matched_rule_id: 'r1', target_library_id: '1', default_label: 'Kids 4K' },
        resolved_label: 'Kids 4K',
      } as never,
    });
    applyAutoLabels([d3], ctx);
    expect(d3.label).toBe("Director's Cut");
  });
});

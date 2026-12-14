import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { i18n } from '@/i18n';
import QualityProfileEditor from '@/components/quality/QualityProfileEditor.vue';
import {
  detectActiveSizeStrategy,
  profileTargetLabel,
  toDraft,
} from '@/components/quality/editor/presets';
import type {
  CustomFormatResponse,
  QualityDefinitionResponse,
  QualityProfileResponse,
  SimulationResponse,
} from '@/api/quality';

const mockSimulate = vi.fn<() => Promise<SimulationResponse>>();
const mockUpdateProfile = vi.fn();
const mockDeleteProfile = vi.fn();
const mockCreateProfile = vi.fn();
const mockGetBadGroups = vi.fn();
const mockListAnimePresets = vi.fn();

vi.mock('@/api/quality', () => ({
  simulateQualityProfile: (...args: unknown[]) => mockSimulate(...(args as [])),
  updateQualityProfile: (...args: unknown[]) => mockUpdateProfile(...args),
  deleteQualityProfile: (...args: unknown[]) => mockDeleteProfile(...args),
  createQualityProfile: (...args: unknown[]) => mockCreateProfile(...args),
  applyQualitySizePreset: vi.fn().mockResolvedValue([]),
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
      rejection_reasons: [],
      custom_format_score: 1200,
      matched_formats: [{ id: 'cf-1', name: 'Prefer H.264', score: 1200 }],
      rank: 1,
      is_best_pick: true,
    },
  ],
};

function makeSimpleProfile(overrides: Partial<QualityProfileResponse> = {}): QualityProfileResponse {
  return {
    id: 'prof-simple-1',
    name: '1080p Living Room',
    media_type: 'movie',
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
    category: 'hdr',
    source: 'trash',
    include_when_renaming: false,
    conditions: [
      { name: 'DV', condition_type: 'hdr', pattern: 'DV', negate: false, required: true },
    ],
  } as CustomFormatResponse,
];

const sampleDefinitions: QualityDefinitionResponse[] = [
  { id: '1', quality_name: 'Remux-2160p', min_mb_per_min: 150, preferred_mb_per_min: 300, max_mb_per_min: 400 },
  { id: '2', quality_name: 'Bluray-1080p', min_mb_per_min: 15, preferred_mb_per_min: 50, max_mb_per_min: 85 },
  { id: '3', quality_name: 'WEBDL-1080p', min_mb_per_min: 10, preferred_mb_per_min: 50, max_mb_per_min: 120 },
] as QualityDefinitionResponse[];

describe('QualityProfileEditor presets helpers', () => {
  it('propagates stage groups and enables sibling tiers in simple mode toDraft', () => {
    const draft = toDraft(makeSimpleProfile());
    const webdl = draft.qualities.find((q) => q.name === 'WEBDL-1080p');
    const webrip = draft.qualities.find((q) => q.name === 'WEBRip-1080p');
    expect(webdl?.group).toBe('WEB 1080p');
    expect(webrip?.group).toBe('WEB 1080p');
    expect(webrip?.allowed).toBe(true);
  });

  it('detects compact size strategy and custom overrides', () => {
    expect(detectActiveSizeStrategy(sampleDefinitions)).toBe('compact');
    const customDefs = [
      { ...sampleDefinitions[0], max_mb_per_min: 999 },
      sampleDefinitions[1],
    ];
    expect(detectActiveSizeStrategy(customDefs)).toBe('custom');
  });

  it('formats profileTargetLabel from cutoff_quality', () => {
    expect(profileTargetLabel(makeSimpleProfile())).toBe('Target: 1080p Blu-ray');
    expect(profileTargetLabel(makeAdvancedProfile())).toBe('Target: 4K Remux');
  });
});

describe('QualityProfileEditor component', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockSimulate.mockResolvedValue(sampleSimulation);
    mockUpdateProfile.mockResolvedValue({});
    mockGetBadGroups.mockResolvedValue({
      source: 'trash',
      custom_url: null,
      groups: ['YTS', 'MeGusta'],
      last_synced_at: null,
      last_error: null,
    });
    mockListAnimePresets.mockResolvedValue([]);
  });

  it('prevents disabling the last allowed stage in simple mode and forces cutoff_format_score=0 on save', async () => {
    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'simple',
        profiles: [makeSimpleProfile()],
        formats: sampleFormats,
        definitions: sampleDefinitions,
      },
    });
    await flushPromises();

    expect(mockSimulate).toHaveBeenCalledTimes(1);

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

    // Save profile -> simple mode forces cutoff_format_score: 0 and includes simple_config
    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    expect(saveBtn).toBeDefined();
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(1);
    const [id, payload] = mockUpdateProfile.mock.calls[0];
    expect(id).toBe('prof-simple-1');
    expect(payload.cutoff_format_score).toBe(0);
    expect(payload.cutoff_quality).toBe('WEBDL-1080p');
    expect(payload.simple_config).toBeTruthy();
  });

  it('guards against disabling the last allowed tier in advanced mode and sends simple_config=null on save', async () => {
    const wrapper = mount(QualityProfileEditor, {
      global: { plugins: [i18n] },
      props: {
        mode: 'advanced',
        profiles: [makeAdvancedProfile()],
        formats: sampleFormats,
        definitions: sampleDefinitions,
      },
    });
    await flushPromises();

    // Unchecking the only allowed tier (4K Remux) emits an error and keeps it allowed
    const remuxRow = wrapper
      .findAll('div')
      .find((d) => d.text().includes('4K Remux') && d.text().includes('TARGET') && d.findAll('input[type="checkbox"]').length === 1);
    expect(remuxRow).toBeDefined();
    const remuxCheckbox = remuxRow!.find('input[type="checkbox"]');
    await remuxCheckbox.trigger('change');
    expect(wrapper.emitted('error')?.[0]?.[0]).toContain('At least one quality tier must remain allowed');

    // Click "Top Priority" stance on DV HDR10 custom format
    const topPickBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Top Priority');
    expect(topPickBtn).toBeDefined();
    await topPickBtn!.trigger('click');

    // Save profile -> advanced mode sends simple_config: null and preserves cutoff_format_score
    const saveBtn = wrapper.findAll('button').find((b) => b.text().includes('Save Profile'));
    await saveBtn!.trigger('click');
    await flushPromises();

    expect(mockUpdateProfile).toHaveBeenCalledTimes(1);
    const [id, payload] = mockUpdateProfile.mock.calls[0];
    expect(id).toBe('prof-adv-1');
    expect(payload.simple_config).toBeNull();
    expect(payload.cutoff_format_score).toBe(10000);
    expect(payload.format_scores['cf-1']).toBeGreaterThan(0);
  });
});

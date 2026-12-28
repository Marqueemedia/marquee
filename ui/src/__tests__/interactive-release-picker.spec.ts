import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import InteractiveReleasePickerModal from '@/components/media/InteractiveReleasePickerModal.vue';
import { useAuthStore } from '@/stores/auth';

const interactiveSearchMock = vi.fn();
const grabReleaseMock = vi.fn();
const listDownloadClientsMock = vi.fn();

vi.mock('@/api/acquisition', () => ({
  interactiveSearch: (...args: unknown[]) => interactiveSearchMock(...args),
  grabRelease: (...args: unknown[]) => grabReleaseMock(...args),
  listDownloadClients: (...args: unknown[]) => listDownloadClientsMock(...args),
}));

function seedPrincipal(permissions: string[]): void {
  const auth = useAuthStore();
  auth.adoptPrincipal({
    user_id: '00000000-0000-0000-0000-000000000001',
    username: 'tester',
    email: null,
    roles: ['User'],
    permissions,
    read_only_mode: false,
  });
}

function makeRelease(overrides: Record<string, unknown> = {}) {
  return {
    indexer_id: '1',
    indexer_name: 'IndexerA',
    guid: 'guid-1',
    title: 'Show.S01E01.1080p.WEB-DL-GRP',
    download_url_redacted: 'https://idx.example/dl/1',
    protocol: 'torrent',
    size_bytes: 2_000_000_000,
    seeders: 50,
    leechers: 5,
    peers: 55,
    age_hours: 12,
    is_freeleech: false,
    flags: [],
    quality: 'WEBDL-1080p',
    quality_rank: 1,
    matched_formats: [],
    custom_format_score: 100,
    accepted: true,
    rejection_reasons: [],
    is_blocklisted: false,
    is_upgrade: false,
    matched_episode_ids: ['101'],
    is_season_pack: false,
    ...overrides,
  };
}

describe('InteractiveReleasePickerModal B10 fixes', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    grabReleaseMock.mockResolvedValue({ outcome: 'grabbed' });
    listDownloadClientsMock.mockResolvedValue([
      { id: '9', name: 'qBittorrent Main', protocol: 'torrent', enabled: true },
      { id: '10', name: 'Disabled Client', protocol: 'usenet', enabled: false },
    ]);
  });

  it('always sends bypass_delay: true and selected download_client_id on manual grab', async () => {
    seedPrincipal(['library.view', 'library.manage', 'queue.manage', 'system.settings']);
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '42',
      query_used: 'Dune',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [makeRelease({ matched_episode_ids: [] })],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '42',
        title: 'Dune',
        mediaType: 'movie',
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(listDownloadClientsMock).toHaveBeenCalledTimes(1);
    const select = wrapper.find('[data-testid="interactive-client-select"]');
    expect(select.exists()).toBe(true);
    expect(select.findAll('option').map((o) => o.text())).toEqual([
      'Client: Auto',
      'qBittorrent Main (torrent)',
    ]);

    await select.setValue('9');
    const grabBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Grab');
    expect(grabBtn).toBeDefined();
    await grabBtn!.trigger('click');
    await flushPromises();

    expect(grabReleaseMock).toHaveBeenCalledWith(
      expect.objectContaining({
        version_target_id: '42',
        bypass_delay: true,
        download_client_id: '9',
      }),
    );
  });

  it('skips listDownloadClients when caller lacks system.settings permission', async () => {
    seedPrincipal(['library.view', 'library.manage', 'queue.manage']);
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '42',
      query_used: 'Dune',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [makeRelease({ matched_episode_ids: [] })],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '42',
        title: 'Dune',
        mediaType: 'movie',
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(listDownloadClientsMock).not.toHaveBeenCalled();
    expect(wrapper.find('[data-testid="interactive-client-select"]').exists()).toBe(false);
  });

  it('opens OverrideEpisodePicker pre-populated with scopeEpisodeIds when overriding a wrong-episode match', async () => {
    seedPrincipal(['library.view', 'library.manage', 'queue.manage']);
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '55',
      query_used: 'Show',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [
        makeRelease({
          accepted: false,
          rejection_reasons: ['Release does not match requested S01E02'],
          matched_episode_ids: ['101'],
        }),
      ],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '55',
        title: 'Show',
        mediaType: 'series',
        season: 1,
        episode: 2,
        scopeEpisodeIds: ['102'],
        availableEpisodes: [
          { id: '101', season_id: '1', season_number: 1, episode_number: 1, title: 'Ep 1' },
          { id: '102', season_id: '1', season_number: 1, episode_number: 2, title: 'Ep 2' },
        ] as never[],
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const overrideBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Override');
    expect(overrideBtn).toBeDefined();
    await overrideBtn!.trigger('click');
    await flushPromises();

    const confirmOverrideBtn = wrapper
      .findAll('button')
      .find((b) => b.text().trim() === 'Confirm Override');
    expect(confirmOverrideBtn).toBeDefined();
    await confirmOverrideBtn!.trigger('click');
    await flushPromises();

    // Should NOT have immediately grabbed wrong episode '101'; should open episode picker instead.
    expect(grabReleaseMock).not.toHaveBeenCalled();

    const pickerConfirmBtn = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Grab for') || b.text().includes('Confirm'));
    expect(pickerConfirmBtn).toBeDefined();
    await pickerConfirmBtn!.trigger('click');
    await flushPromises();

    expect(grabReleaseMock).toHaveBeenCalledWith(
      expect.objectContaining({
        episode_ids: ['102'],
        bypass_delay: true,
      }),
    );
  });

  it('filters download clients by protocolFilter, resets selection, and blocks mismatched grabs', async () => {
    seedPrincipal(['library.view', 'library.manage', 'queue.manage', 'system.settings']);
    listDownloadClientsMock.mockResolvedValue([
      { id: '9', name: 'qBittorrent Main', protocol: 'torrent', enabled: true },
      { id: '11', name: 'SABnzbd Main', protocol: 'usenet', enabled: true },
    ]);
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '42',
      query_used: 'Dune',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [makeRelease({ protocol: 'torrent', matched_episode_ids: [] })],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '42',
        title: 'Dune',
        mediaType: 'movie',
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    const clientSelect = wrapper.find('[data-testid="interactive-client-select"]');
    const protocolSelect = wrapper.find('select[aria-label="Protocol filter"]');
    await clientSelect.setValue('11');

    // Attempt to grab a torrent release with a usenet client selected → inline error, no API call
    const grabBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Grab');
    await grabBtn!.trigger('click');
    await flushPromises();
    expect(grabReleaseMock).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('does not support torrent releases');

    // Switching protocol filter to torrent hides SABnzbd and resets selectedClientId to Auto
    await protocolSelect.setValue('torrent');
    await flushPromises();
    expect(clientSelect.findAll('option').map((o) => o.text())).toEqual([
      'Client: Auto',
      'qBittorrent Main (torrent)',
    ]);
    expect((clientSelect.element as HTMLSelectElement).value).toBe('');
  });

  it('opens OverrideEpisodePicker for season-wide unparsed overrides and surfaces inline grab errors', async () => {
    const { ApiClientError } = await import('@/lib/api');
    seedPrincipal(['library.view', 'library.manage', 'queue.manage']);
    grabReleaseMock.mockRejectedValueOnce(
      new ApiClientError(409, 'Active download claim exists'),
    );
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '55',
      query_used: 'Show',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [
        makeRelease({
          accepted: false,
          rejection_reasons: ['Could not match release to any known episode'],
          matched_episode_ids: [],
        }),
      ],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '55',
        title: 'Show',
        mediaType: 'series',
        season: 1,
        episode: null,
        scopeEpisodeIds: ['101', '102'],
        availableEpisodes: [
          { id: '101', season_id: '1', season_number: 1, episode_number: 1, title: 'Ep 1' },
          { id: '102', season_id: '1', season_number: 1, episode_number: 2, title: 'Ep 2' },
        ] as never[],
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    await wrapper.findAll('button').find((b) => b.text().trim() === 'Override')!.trigger('click');
    await flushPromises();
    await wrapper.findAll('button').find((b) => b.text().trim() === 'Confirm Override')!.trigger('click');
    await flushPromises();

    expect(grabReleaseMock).not.toHaveBeenCalled();
    const confirmGrab = wrapper
      .findAll('button')
      .find((b) => b.text().includes('Grab for 2 Episode(s)'));
    expect(confirmGrab).toBeDefined();
    await confirmGrab!.trigger('click');
    await flushPromises();

    expect(grabReleaseMock).toHaveBeenCalledWith(
      expect.objectContaining({ episode_ids: ['101', '102'], bypass_delay: true }),
    );
    expect(wrapper.find('[role="alert"]').text()).toContain('Active download claim exists');
  });

  it('disables grabbing in Read-Only Safe Mode with an accurate tooltip and hides client override select', async () => {
    const auth = useAuthStore();
    auth.adoptPrincipal({
      user_id: '00000000-0000-0000-0000-000000000001',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['library.view', 'library.manage', 'queue.manage', 'system.settings'],
      read_only_mode: true,
    });
    interactiveSearchMock.mockResolvedValue({
      version_target_id: '42',
      query_used: 'Dune',
      has_quality_profile: true,
      indexers_queried: 1,
      indexer_errors: [],
      indexer_telemetry: [],
      releases: [makeRelease({ matched_episode_ids: [] })],
    });

    const wrapper = mount(InteractiveReleasePickerModal, {
      props: {
        open: true,
        targetId: '42',
        title: 'Dune',
        mediaType: 'movie',
        canGrab: true,
      },
      global: { plugins: [i18n], stubs: { teleport: true } },
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="interactive-client-select"]').exists()).toBe(false);
    const grabBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Grab');
    expect(grabBtn).toBeDefined();
    expect(grabBtn!.attributes('disabled')).toBeDefined();
    expect(grabBtn!.attributes('title')).toBe('Disabled in Read-Only Safe Mode');
  });
});

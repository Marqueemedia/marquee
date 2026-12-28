import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import ManualImportModal from '@/components/activity/ManualImportModal.vue';
import type { QueueEntryResponse } from '@/api/acquisition';
import type { ManualImportCandidateResponse } from '@/api/mediaManagement';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const manualImportMock = vi.fn();
const scanManualImportMock = vi.fn();
const listTargetsMock = vi.fn();
const getMediaMock = vi.fn();
const browseFilesystemMock = vi.fn();

vi.mock('@/api/acquisition', () => ({
  manualImportTrackedDownload: (...args: unknown[]) => manualImportMock(...args),
}));

vi.mock('@/api/mediaManagement', () => ({
  scanManualImport: (...args: unknown[]) => scanManualImportMock(...args),
}));

vi.mock('@/api/targets', () => ({
  listTargets: (...args: unknown[]) => listTargetsMock(...args),
}));

vi.mock('@/api/media', () => ({
  getMedia: (...args: unknown[]) => getMediaMock(...args),
}));

vi.mock('@/api/system', () => ({
  browseFilesystem: (...args: unknown[]) => browseFilesystemMock(...args),
}));

function seedPrincipal(): void {
  const auth = useAuthStore();
  auth.adoptPrincipal({
    user_id: '00000000-0000-0000-0000-000000000001',
    username: 'admin',
    email: null,
    roles: ['Admin'],
    permissions: ['queue.manage', 'library.manage', 'library.delete'],
    can_write: true,
    read_only_mode: false,
  } as never);
}

const sampleEntry = {
  item: {
    client_id: '1',
    client_name: 'qBit',
    client_type: 'qbittorrent',
    protocol: 'torrent',
    external_id: 'abc123',
    title: 'Show.S01.1080p',
    status: 'completed',
    size_bytes: 1000,
    remaining_bytes: 0,
    progress_pct: 100,
    download_speed_bps: 0,
    mapped_output_path: '/downloads/show',
  },
  tracked_download: {
    id: 42,
    client_id: 1,
    external_id: 'abc123',
    protocol: 'torrent',
    release_title: 'Show.S01.1080p',
    media_item_id: 10,
    version_target_id: 20,
    state: 'needs_manual_import',
    status_message: 'Manual import required',
    episode_ids: [],
    retry_count: 0,
    fallback_triggered: false,
    files_checked: true,
  },
} as unknown as QueueEntryResponse;

const twoCandidates: ManualImportCandidateResponse[] = [
  {
    path: '/downloads/show/Show.S01E01.mkv',
    name: 'Show.S01E01.mkv',
    relative_path: 'Show.S01E01.mkv',
    size_bytes: 500,
    quality: 'WEBDL-1080p',
    parsed_season: 1,
    parsed_episodes: [1],
    version_target_id: 20,
    episode_ids: [101],
    rejections: [],
  },
  {
    path: '/downloads/show/Show.S01E02.mkv',
    name: 'Show.S01E02.mkv',
    relative_path: 'Show.S01E02.mkv',
    size_bytes: 500,
    quality: 'WEBDL-1080p',
    parsed_season: 1,
    parsed_episodes: [2],
    version_target_id: 20,
    episode_ids: [102],
    rejections: [],
  },
] as unknown as ManualImportCandidateResponse[];

function mountModal() {
  return mount(ManualImportModal, {
    props: { open: true, entry: sampleEntry },
    global: {
      stubs: {
        ArchitecturalModal: {
          props: ['open', 'title'],
          template: '<div><slot /><slot name="footer" /></div>',
        },
      },
    },
  });
}

describe('ManualImportModal keep_open safety', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    seedPrincipal();
    listTargetsMock.mockResolvedValue({
      items: [{ id: 20, media_item_id: 10, label: 'Default', library_name: 'TV' }],
      total: 1,
      page: 1,
      page_size: 100,
    });
    getMediaMock.mockResolvedValue({
      id: 10,
      media_type: 'series',
      title: 'Show',
      seasons: [
        {
          season_number: 1,
          episodes: [
            { id: 101, season_number: 1, episode_number: 1, title: 'One' },
            { id: 102, season_number: 1, episode_number: 2, title: 'Two' },
          ],
        },
      ],
    });
    browseFilesystemMock.mockResolvedValue({
      path: '/downloads/show',
      parent: '/downloads',
      entries: [],
    });
    scanManualImportMock.mockResolvedValue(twoCandidates);
  });

  it('keeps keep_open=true on later batch items when an earlier item fails', async () => {
    manualImportMock
      .mockRejectedValueOnce(new ApiClientError(500, 'disk error'))
      .mockResolvedValueOnce({});

    const wrapper = mountModal();
    await flushPromises();

    const scanBtn = wrapper.findAll('button').find((b) => b.text().includes('Scan Folder'))!;
    await scanBtn.trigger('click');
    await flushPromises();

    const importBtn = wrapper.findAll('button').find((b) => b.text().includes('Import Selected (2)'))!;
    await importBtn.trigger('click');
    await flushPromises();

    expect(manualImportMock).toHaveBeenCalledTimes(2);
    expect(manualImportMock.mock.calls[0]?.[1]?.keep_open).toBe(true);
    expect(manualImportMock.mock.calls[1]?.[1]?.keep_open).toBe(true);
    expect(wrapper.emitted('close')).toBeUndefined();
  });

  it('keeps keep_open=true and stays open when only a subset of candidates is selected', async () => {
    manualImportMock.mockResolvedValue({});

    const wrapper = mountModal();
    await flushPromises();

    const scanBtn = wrapper.findAll('button').find((b) => b.text().includes('Scan Folder'))!;
    await scanBtn.trigger('click');
    await flushPromises();

    const checkboxes = wrapper.findAll('input[type="checkbox"]');
    await checkboxes[checkboxes.length - 1]!.setValue(false);
    await flushPromises();

    const importBtn = wrapper.findAll('button').find((b) => b.text().includes('Import Selected (1)'))!;
    await importBtn.trigger('click');
    await flushPromises();

    expect(manualImportMock).toHaveBeenCalledTimes(1);
    expect(manualImportMock.mock.calls[0]?.[1]?.keep_open).toBe(true);
    expect(wrapper.emitted('close')).toBeUndefined();
  });

  it('sends keep_open=false only on the final candidate and closes when all succeed', async () => {
    manualImportMock.mockResolvedValue({});

    const wrapper = mountModal();
    await flushPromises();

    const scanBtn = wrapper.findAll('button').find((b) => b.text().includes('Scan Folder'))!;
    await scanBtn.trigger('click');
    await flushPromises();

    const importBtn = wrapper.findAll('button').find((b) => b.text().includes('Import Selected (2)'))!;
    await importBtn.trigger('click');
    await flushPromises();

    expect(manualImportMock).toHaveBeenCalledTimes(2);
    expect(manualImportMock.mock.calls[0]?.[1]?.keep_open).toBe(true);
    expect(manualImportMock.mock.calls[1]?.[1]?.keep_open).toBe(false);
    expect(wrapper.emitted('close')).toHaveLength(1);
  });
});

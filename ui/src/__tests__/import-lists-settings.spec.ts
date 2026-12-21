import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import ImportListsSettingsView from '@/views/settings/ImportListsSettingsView.vue';
import type { ImportListResponse } from '@/api/importLists';

const listImportListsMock = vi.fn();
const createImportListMock = vi.fn();
const updateImportListMock = vi.fn();
const deleteImportListMock = vi.fn();
const listLibrariesMock = vi.fn();
const listQualityProfilesMock = vi.fn();
const listUsersMock = vi.fn();

vi.mock('@/api/importLists', () => ({
  listImportLists: (...args: unknown[]) => listImportListsMock(...args),
  createImportList: (...args: unknown[]) => createImportListMock(...args),
  updateImportList: (...args: unknown[]) => updateImportListMock(...args),
  deleteImportList: (...args: unknown[]) => deleteImportListMock(...args),
  testImportList: vi.fn(),
  syncImportList: vi.fn(),
  syncAllImportLists: vi.fn(),
  browseMdbListLists: vi.fn(),
}));

vi.mock('@/api/libraries', () => ({
  listLibraries: (...args: unknown[]) => listLibrariesMock(...args),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: (...args: unknown[]) => listQualityProfilesMock(...args),
}));

vi.mock('@/api/iam', () => ({
  listUsers: (...args: unknown[]) => listUsersMock(...args),
}));

const ADMIN_ID = '00000000-0000-0000-0000-000000000001';
const REQUESTER_ID = '00000000-0000-0000-0000-000000000002';

function seedAuth(permissions: string[]) {
  const auth = useAuthStore();
  auth.principal = {
    user_id: ADMIN_ID,
    username: 'admin',
    email: 'admin@example.test',
    roles: ['Admin'],
    permissions,
    read_only_mode: false,
    recycle_bin_path: null,
  };
}

function sampleList(overrides: Partial<ImportListResponse> = {}): ImportListResponse {
  return {
    id: '10',
    name: 'Weekend Sci-Fi',
    provider: 'mdblist',
    enabled: true,
    action: 'create_request',
    media_filter: 'movie',
    config: { username: 'alice', slug: 'sci-fi', limit: 100 },
    has_secret_override: false,
    show_on_discover: true,
    discover_sort_order: 50,
    target_library_id: '3',
    quality_profile_id: '7',
    root_folder_id: '9',
    monitored: true,
    search_on_add: false,
    min_rating: null,
    min_year: null,
    max_items_per_sync: 25,
    sync_interval_minutes: 720,
    request_user_id: REQUESTER_ID,
    tag_ids: ['4', '5'],
    last_synced_at: '2026-12-20T00:00:00Z',
    last_sync_status: 'partial',
    last_sync_error: '2 item(s) failed during sync',
    last_item_count: 14,
    created_at: '2026-12-19T00:00:00Z',
    updated_at: '2026-12-20T00:00:00Z',
    ...overrides,
  };
}

describe('ImportListsSettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    listLibrariesMock.mockResolvedValue([
      { id: '3', name: 'Movies', media_type: 'movie' },
    ]);
    listQualityProfilesMock.mockResolvedValue([
      { id: '7', name: 'HD 1080p' },
    ]);
    listUsersMock.mockResolvedValue([
      { id: ADMIN_ID, username: 'admin', disabled: false },
      { id: REQUESTER_ID, username: 'alice', disabled: false },
    ]);
    createImportListMock.mockResolvedValue(sampleList());
    updateImportListMock.mockResolvedValue(sampleList());
    deleteImportListMock.mockResolvedValue(undefined);
  });

  it('displays partial sync errors, preserves advanced fields on edit, and confirms delete', async () => {
    seedAuth(['system.settings', 'system.users']);
    listImportListsMock.mockResolvedValue([sampleList()]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    // Partial sync error message is rendered visibly.
    expect(wrapper.text()).toContain('Partial: 2 item(s) failed during sync');

    // Open Edit modal: username+slug populates URL, action is create_request, request_user_id is selected.
    const editBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Edit');
    expect(editBtn).toBeDefined();
    await editBtn!.trigger('click');
    await flushPromises();

    const urlInput = wrapper.find('input[placeholder*="mdblist.com"]');
    expect((urlInput.element as HTMLInputElement).value).toBe(
      'https://mdblist.com/lists/alice/sci-fi',
    );

    const selects = wrapper.findAll('select');
    const actionSelect = selects[0]!;
    expect(actionSelect.html()).toContain('value="create_request"');
    expect((actionSelect.element as HTMLSelectElement).value).toBe('create_request');

    // Save without touching advanced fields: root_folder_id, request_user_id, and tag_ids MUST be preserved!
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(updateImportListMock).toHaveBeenCalledTimes(1);
    const [, body] = updateImportListMock.mock.calls[0]!;
    expect(body).toMatchObject({
      action: 'create_request',
      target_library_id: '3',
      quality_profile_id: '7',
      root_folder_id: '9',
      request_user_id: REQUESTER_ID,
      tag_ids: ['4', '5'],
    });

    // Clicking Delete opens ConfirmModal instead of deleting immediately.
    const deleteBtn = wrapper.find('button[aria-label="Delete import list Weekend Sci-Fi"]');
    expect(deleteBtn.exists()).toBe(true);
    await deleteBtn.trigger('click');
    await flushPromises();

    expect(deleteImportListMock).not.toHaveBeenCalled();
    const confirmBtn = wrapper.find('button[data-confirm]');
    expect(confirmBtn.exists()).toBe(true);
    await confirmBtn.trigger('click');
    await flushPromises();

    expect(deleteImportListMock).toHaveBeenCalledWith('10');
  });

  it('defaults create_request user to current principal when caller lacks system.users', async () => {
    seedAuth(['system.settings']);
    listImportListsMock.mockResolvedValue([]);

    const wrapper = mount(ImportListsSettingsView, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(listUsersMock).not.toHaveBeenCalled();

    const addBtn = wrapper.findAll('button').find((b) => b.text().includes('Add Import List'));
    await addBtn!.trigger('click');
    await flushPromises();

    await wrapper.find('input[placeholder="Top Sci-Fi Movies"]').setValue('My Requests');
    await wrapper.find('input[placeholder*="mdblist.com"]').setValue('12345');

    const actionSelect = wrapper.findAll('select')[0]!;
    await actionSelect.setValue('create_request');
    await flushPromises();

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createImportListMock).toHaveBeenCalledTimes(1);
    expect(createImportListMock.mock.calls[0]![0]).toMatchObject({
      action: 'create_request',
      request_user_id: ADMIN_ID,
    });
  });
});

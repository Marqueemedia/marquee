import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import MyListsSection from '@/components/account/MyListsSection.vue';

const listAccountListsMock = vi.fn();
const createAccountListMock = vi.fn();
const updateAccountListMock = vi.fn();
const deleteAccountListMock = vi.fn();
const testAccountListMock = vi.fn();
const syncAccountListMock = vi.fn();
const getAccountListOAuthProvidersMock = vi.fn();
const setSharedListVisibilityMock = vi.fn();

vi.mock('@/api/accountLists', () => ({
  listAccountLists: (...args: unknown[]) => listAccountListsMock(...args),
  createAccountList: (...args: unknown[]) => createAccountListMock(...args),
  updateAccountList: (...args: unknown[]) => updateAccountListMock(...args),
  deleteAccountList: (...args: unknown[]) => deleteAccountListMock(...args),
  testAccountList: (...args: unknown[]) => testAccountListMock(...args),
  syncAccountList: (...args: unknown[]) => syncAccountListMock(...args),
  getAccountListOAuthProviders: (...args: unknown[]) => getAccountListOAuthProvidersMock(...args),
  startAccountListOAuth: vi.fn(),
  pollAccountListOAuth: vi.fn(),
  browseAccountMdbListLists: vi.fn(),
  browseAccountTraktLists: vi.fn(),
  setSharedListVisibility: (...args: unknown[]) => setSharedListVisibilityMock(...args),
}));

describe('MyListsSection', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    const auth = useAuthStore();
    auth.principal = {
      user_id: '00000000-0000-0000-0000-000000000002',
      username: 'alice',
      email: 'alice@example.test',
      roles: ['Requester'],
      permissions: ['library.view', 'calendar.view', 'requests.create', 'lists.personal'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    getAccountListOAuthProvidersMock.mockResolvedValue({
      plex: true,
      trakt: true,
      tmdb: true,
      simkl: true,
      anilist: true,
      myanimelist: true,
      mdblist: true,
    });
    createAccountListMock.mockResolvedValue({ id: '99' });
    setSharedListVisibilityMock.mockResolvedValue(undefined);
  });

  it('displays 15-list cap, creates a personal list, and toggles shared server list visibility', async () => {
    listAccountListsMock.mockResolvedValue({
      personal_lists_enabled: true,
      max_personal_lists: 15,
      lists: [],
      shared_lists: [
        {
          id: '10',
          name: 'Server Trending',
          provider: 'tmdb',
          item_count: 20,
          last_synced_at: null,
          hidden: false,
          shared_with_users: true,
        },
      ],
    });

    const wrapper = mount(MyListsSection, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="personal-list-count"]').text()).toBe('0 / 15');
    expect(wrapper.find('[data-testid="shared-server-lists"]').text()).toContain('Server Trending');

    // Toggle shared list hidden
    await wrapper.find('[data-testid="toggle-shared-10"]').trigger('click');
    await flushPromises();
    expect(setSharedListVisibilityMock).toHaveBeenCalledWith('10', true);
    expect(wrapper.find('[data-testid="toggle-shared-10"]').text()).toContain('Show');

    // Create a personal Letterboxd list
    await wrapper
      .findAll('button')
      .find((b) => b.text().includes('Add List'))!
      .trigger('click');
    await flushPromises();

    await wrapper.find('button[data-provider="letterboxd"]').trigger('click');
    await flushPromises();
    expect(wrapper.find('button[data-provider="custom_json"]').exists()).toBe(false);
    expect(wrapper.find('button[data-provider="custom_rss"]').exists()).toBe(false);
    await wrapper.find('input[placeholder*="Letterboxd"]').setValue('My Letterboxd');
    await wrapper.find('input[placeholder*="username"]').setValue('alice');
    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(createAccountListMock).toHaveBeenCalledTimes(1);
    const [body] = createAccountListMock.mock.calls[0]!;
    expect(body.provider).toBe('letterboxd');
    expect(body.action).toBe('browse_only');
    expect(body.show_on_discover).toBe(true);
  });

  it('hides personal list creation for Viewer while still allowing shared server list hide/show', async () => {
    const auth = useAuthStore();
    auth.principal!.permissions = ['library.view', 'calendar.view'];
    listAccountListsMock.mockResolvedValue({
      personal_lists_enabled: false,
      max_personal_lists: 15,
      lists: [],
      shared_lists: [
        {
          id: '11',
          name: 'Oscar Winners',
          provider: 'tmdb',
          item_count: 15,
          last_synced_at: null,
          hidden: true,
          shared_with_users: true,
        },
      ],
    });

    const wrapper = mount(MyListsSection, {
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    expect(wrapper.find('[data-testid="personal-list-count"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="toggle-shared-11"]').text()).toContain('Show');
  });
});

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createMemoryHistory, createRouter } from 'vue-router';
import UnmatchedTitlesTab from '@/components/activity/unmatched/UnmatchedTitlesTab.vue';

const lookupMediaMock = vi.fn();
const rematchMediaItemMock = vi.fn();

vi.mock('@/api/media', () => ({
  lookupMedia: (...args: unknown[]) => lookupMediaMock(...args),
  rematchMediaItem: (...args: unknown[]) => rematchMediaItemMock(...args),
}));

describe('UnmatchedTitlesTab', () => {
  beforeEach(() => {
    lookupMediaMock.mockReset();
    rematchMediaItemMock.mockReset();
  });

  it('offers In Library link and Merge confirmation when TMDB result already exists in library', async () => {
    lookupMediaMock.mockResolvedValueOnce([
      {
        tmdb_id: 438631,
        title: 'Dune',
        year: 2021,
        overview: 'Arrakis',
        local_media_item_id: '10',
      },
      {
        tmdb_id: 841,
        title: 'Dune',
        year: 1984,
        overview: 'Classic',
        local_media_item_id: null,
      },
      {
        tmdb_id: null,
        title: 'Dune 4K Copy',
        year: 2021,
        local_media_item_id: '55',
      },
    ]);
    rematchMediaItemMock.mockResolvedValueOnce({ id: '10', title: 'Dune' });

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div />' } },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();

    const wrapper = mount(UnmatchedTitlesTab, {
      props: {
        items: [
          {
            id: '55',
            title: 'Dune 4K Copy',
            year: 2021,
            media_type: 'movie',
            library_id: '2',
            library_name: 'Movies 4K',
            folder_path: 'Dune (2021) 4K',
            sample_file: 'Dune.2021.2160p.mkv',
            file_count: 1,
            total_size_bytes: 20_000_000_000,
          },
        ],
        loading: false,
        canManage: true,
      },
      global: {
        plugins: [router],
      },
    });

    const matchToggle = wrapper.findAll('button').find((b) => b.text().includes('Match Title'));
    expect(matchToggle).toBeDefined();
    await matchToggle!.trigger('click');
    await flushPromises();

    // Unmatched local item without tmdb_id is filtered out; existing TMDB hit gets In Library + Merge
    expect(wrapper.text()).toContain('TMDB #438631');
    expect(wrapper.text()).toContain('In Library');
    const mergeBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Merge');
    const selectBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Select');
    expect(mergeBtn).toBeDefined();
    expect(selectBtn).toBeDefined();

    await mergeBtn!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('Merge "Dune 4K Copy" into "Dune"');
    expect(wrapper.text()).toContain('View Existing');

    const confirmBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Confirm Merge');
    expect(confirmBtn).toBeDefined();
    await confirmBtn!.trigger('click');
    await flushPromises();

    expect(rematchMediaItemMock).toHaveBeenCalledWith('55', {
      tmdb_id: 438631,
      merge_if_exists: true,
    });
    expect(wrapper.emitted('matched')?.[0]?.[0]).toContain('Merged "Dune 4K Copy" into "Dune"');

    wrapper.unmount();
  });

  it('supports matching an unmatched TV series strictly by TVDB ID', async () => {
    lookupMediaMock.mockResolvedValueOnce([
      {
        tmdb_id: null,
        tvdb_id: 81189,
        title: 'Breaking Bad',
        year: 2008,
        overview: 'Chemistry teacher turns criminal.',
        local_media_item_id: null,
      },
    ]);
    rematchMediaItemMock.mockResolvedValueOnce({ id: '77', title: 'Breaking Bad' });

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/', component: { template: '<div />' } },
        { path: '/media/:id', component: { template: '<div />' } },
      ],
    });
    await router.push('/');
    await router.isReady();

    const wrapper = mount(UnmatchedTitlesTab, {
      props: {
        items: [
          {
            id: '77',
            title: 'Breaking Bad',
            year: 2008,
            media_type: 'series',
            library_id: '3',
            library_name: 'TV Shows',
            folder_path: 'Breaking Bad (2008)',
            sample_file: 'Breaking.Bad.S01E01.mkv',
            file_count: 1,
            total_size_bytes: 2_000_000_000,
          },
        ],
        loading: false,
        canManage: true,
      },
      global: {
        plugins: [router],
      },
    });

    const matchToggle = wrapper.findAll('button').find((b) => b.text().includes('Match Title'));
    expect(matchToggle).toBeDefined();
    await matchToggle!.trigger('click');
    await flushPromises();

    expect(wrapper.text()).toContain('TVDB #81189');
    const selectBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Select');
    expect(selectBtn).toBeDefined();
    await selectBtn!.trigger('click');
    await flushPromises();

    expect(rematchMediaItemMock).toHaveBeenCalledWith('77', {
      tvdb_id: 81189,
    });
    expect(wrapper.emitted('matched')?.[0]?.[0]).toContain('TVDB #81189');

    wrapper.unmount();
  });
});

/**
 * Vitest unit tests for v3.0-M5 Wave W12 UI:
 * - `PersonalTasteShelves.vue` (renders rails, hides when empty, respects `hideOwned` & `filterQuery`),
 * - `RequestMediaModal.vue` (missing-prequel nudge banner, dynamic quota cost, batch submission),
 * - `SearchAutomationTab.vue` (`sequel_warmup_enabled` opt-in toggle).
 */
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { i18n } from '@/i18n';
import PersonalTasteShelves from '@/components/discover/PersonalTasteShelves.vue';
import RequestMediaModal from '@/components/media/RequestMediaModal.vue';
import SearchAutomationTab from '@/components/settings/indexers/SearchAutomationTab.vue';

const mockGetRequestOptions = vi.fn();
const mockCreateRequest = vi.fn();

vi.mock('@/api/requests', () => ({
  getRequestOptions: (...a: unknown[]) => mockGetRequestOptions(...a),
  createRequest: (...a: unknown[]) => mockCreateRequest(...a),
  listRequestRequesters: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/watchlist', () => ({
  addWatchlistItem: vi.fn().mockResolvedValue({}),
  removeWatchlistItem: vi.fn().mockResolvedValue(undefined),
}));

describe('PersonalTasteShelves', () => {
  it('renders nothing when shelves are empty', () => {
    const wrapper = mount(PersonalTasteShelves, {
      props: {
        shelves: [],
        hideOwned: false,
        filterQuery: '',
        canManage: false,
        canCreateRequests: true,
      },
      global: { plugins: [i18n] },
    });
    expect(wrapper.findAll('[data-personal-taste-shelf]').length).toBe(0);
  });

  it('renders taste rails and honors hideOwned and filterQuery', () => {
    const wrapper = mount(PersonalTasteShelves, {
      props: {
        shelves: [
          {
            id: 'taste:server-gems',
            kind: 'unwatched_server_gems',
            title: 'Unwatched Server Gems For You',
            subtitle: 'Sci-Fi',
            seed_media_item_id: null,
            seed_person_id: null,
            items: [
              {
                tmdb_id: 329865,
                media_type: 'movies',
                title: 'Arrival',
                year: 2016,
                in_library: true,
                media_item_id: '1',
                in_watchlist: false,
                request_status: null,
                available_profile_ids: ['1'],
                popularity: 0,
              },
              {
                tmdb_id: 603,
                media_type: 'movies',
                title: 'The Matrix',
                year: 1999,
                in_library: false,
                media_item_id: null,
                in_watchlist: false,
                request_status: null,
                available_profile_ids: [],
                popularity: 0,
              },
            ],
          },
        ],
        hideOwned: true,
        filterQuery: 'matrix',
        canManage: false,
        canCreateRequests: true,
      },
      global: { plugins: [i18n] },
    });

    const rails = wrapper.findAll('[data-personal-taste-shelf]');
    expect(rails.length).toBe(1);
    expect(rails[0]!.text()).toContain('Unwatched Server Gems For You');
    expect(rails[0]!.text()).toContain('The Matrix');
    expect(rails[0]!.text()).not.toContain('Arrival');
  });
});

describe('RequestMediaModal missing-prequel nudge', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockGetRequestOptions.mockResolvedValue({
      requests_enabled: true,
      allow_requester_note: true,
      media_type: 'movie',
      tmdb_id: 1100988,
      in_library: false,
      media_item_id: null,
      is_daily_series: false,
      missing_prequels: [
        {
          media_type: 'movie',
          tmdb_id: 170,
          title: '28 Days Later',
          year: 2002,
          release_date: '2002-11-01',
          poster_url: null,
          collection_name: '28 Days Later Collection',
        },
        {
          media_type: 'movie',
          tmdb_id: 1562,
          title: '28 Weeks Later',
          year: 2007,
          release_date: '2007-05-11',
          poster_url: null,
          collection_name: '28 Days Later Collection',
        },
      ],
      profiles: [
        {
          quality_profile_id: '1',
          name: '1080p HD',
          auto_approve: false,
          already_available: false,
          already_requested: false,
          existing_request_status: null,
          existing_target_id: null,
          is_daily_preset: false,
        },
      ],
      seasons: [],
      quota: {
        movie: { limit: 2, window_days: 30, used: 0, remaining: 2, unlimited: false, resets_at: null },
        tv: { limit: 0, window_days: 30, used: 0, remaining: null, unlimited: true, resets_at: null },
        tv_quota_mode: 'series',
      },
    });
    mockCreateRequest.mockResolvedValue({ id: '1' });
  });

  it('shows missing prequels, enforces combined quota cost, and submits prequel IDs when quota permits', async () => {
    const wrapper = mount(RequestMediaModal, {
      props: {
        open: true,
        mediaType: 'movie',
        tmdbId: 1100988,
        title: '28 Years Later',
        year: 2025,
      },
      global: { plugins: [i18n], stubs: { Teleport: true } },
    });
    await flushPromises();

    const banner = wrapper.find('[data-missing-prequels-banner]');
    expect(banner.exists()).toBe(true);
    expect(banner.text()).toContain('28 Days Later (2002)');
    expect(banner.text()).toContain('28 Weeks Later (2007)');

    // Checking +2 prequels makes cost 3 > limit 2 -> submit disabled.
    const checkbox = wrapper.find('[data-include-prequels-checkbox]');
    await checkbox.setValue(true);
    await flushPromises();
    const submitBtn = wrapper.findAll('button').find((b) => b.text().includes('Submit Request'));
    expect(submitBtn?.attributes('disabled')).toBeDefined();

    // Unchecking restores cost 1 <= limit 2 -> submit succeeds with empty prequel list.
    await checkbox.setValue(false);
    await flushPromises();
    await submitBtn!.trigger('click');
    await flushPromises();
    expect(mockCreateRequest).toHaveBeenCalledWith(
      expect.objectContaining({
        tmdb_id: 1100988,
        also_request_prequel_tmdb_ids: [],
      }),
    );
  });
});

describe('SearchAutomationTab sequel_warmup_enabled toggle', () => {
  it('toggles sequel_warmup_enabled on the form model', async () => {
    const form = {
      rss_sync_interval_minutes: 15,
      missing_upgrade_sweep_interval_minutes: 60,
      sweep_batch_size: 25,
      sweep_cooldown_hours: 24,
      max_auto_grabs_per_hour: 10,
      propers_repacks_policy: 'prefer_and_upgrade' as const,
      auto_search_on_add: true,
      broadcast_pre_air_guard_enabled: true,
      sequel_warmup_enabled: false,
    };
    const wrapper = mount(SearchAutomationTab, {
      props: { form, saving: false },
      global: { plugins: [i18n] },
    });
    const cb = wrapper.find('[data-sequel-warmup-checkbox]');
    expect(cb.exists()).toBe(true);
    await cb.setValue(true);
    expect(form.sequel_warmup_enabled).toBe(true);
  });
});

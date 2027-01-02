import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import MatchmakerView from '@/views/discover/MatchmakerView.vue';
import RewindView from '@/views/account/RewindView.vue';
import ProfileView from '@/views/account/ProfileView.vue';
import { useAuthStore } from '@/stores/auth';
import { usePreferencesStore } from '@/stores/preferences';

const mockGetMatchmakerUsers = vi.fn();
const mockGetMatchmakerOverlap = vi.fn();
const mockCreateMatchmakerRoom = vi.fn();
const mockGetMatchmakerRoom = vi.fn();
const mockJoinMatchmakerRoom = vi.fn();
const mockVoteMatchmakerRoom = vi.fn();
const mockLeaveMatchmakerRoom = vi.fn();
const mockGetPersonalRewind = vi.fn();

const sseHandlers = new Map<string, (payload: unknown) => void>();

vi.mock('@/api/matchmaker', () => ({
  getMatchmakerUsers: () => mockGetMatchmakerUsers(),
  getMatchmakerOverlap: (q: unknown) => mockGetMatchmakerOverlap(q),
  createMatchmakerRoom: (b: unknown) => mockCreateMatchmakerRoom(b),
  getMatchmakerRoom: (code: string) => mockGetMatchmakerRoom(code),
  joinMatchmakerRoom: (code: string) => mockJoinMatchmakerRoom(code),
  voteMatchmakerRoom: (code: string, b: unknown) => mockVoteMatchmakerRoom(code, b),
  leaveMatchmakerRoom: (code: string) => mockLeaveMatchmakerRoom(code),
}));

vi.mock('@/api/rewind', () => ({
  getPersonalRewind: (period?: string) => mockGetPersonalRewind(period),
}));

vi.mock('@/composables/useSseEvent', () => ({
  useSseEvent: (name: string, handler: (payload: unknown) => void) => {
    sseHandlers.set(name, handler);
    return () => {
      sseHandlers.delete(name);
    };
  },
}));

vi.mock('@/api/security', () => ({
  listApiKeys: vi.fn().mockResolvedValue([]),
  listSessions: vi.fn().mockResolvedValue([]),
  deleteApiKey: vi.fn().mockResolvedValue(undefined),
  revokeSession: vi.fn().mockResolvedValue(undefined),
  revokeOtherSessions: vi.fn().mockResolvedValue({ revoked: 0 }),
}));

const CARD_ARRIVAL = {
  media_type: 'movie',
  tmdb_id: 329865,
  title: 'Arrival',
  year: 2016,
  overview: 'A linguist works with the military to communicate with alien lifeforms.',
  poster_url: null,
  backdrop_url: null,
  runtime_mins: 116,
  genres: ['Sci-Fi', 'Drama'],
  imdb_rating: 7.9,
  tmdb_rating: 7.6,
  is_available_now: true,
  media_item_id: '10',
  shared_user_ids: ['u-alice', 'u-bob'],
  shared_usernames: ['alice', 'bob'],
  shared_user_count: 2,
  source: 'watchlist',
};

describe('Movie Night Matchmaker, Marquee Rewind & Profile Privacy', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    sseHandlers.clear();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  function makeRouter() {
    return createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/discover', component: { template: '<div />' } },
        { path: '/discover/matchmaker', component: MatchmakerView },
        { path: '/discover/:mediaType/:tmdbId', component: { template: '<div />' } },
        { path: '/media/:id', component: { template: '<div />' } },
        { path: '/person/:tmdbId', component: { template: '<div />' } },
        { path: '/account/profile', component: ProfileView },
        { path: '/account/appearance', component: { template: '<div />' } },
        { path: '/account/rewind', component: RewindView },
      ],
    });
  }

  it('MatchmakerView computes overlap, starts a room, votes via button/keyboard, and handles SSE match', async () => {
    mockGetMatchmakerUsers.mockResolvedValue([
      {
        user_id: 'u-alice',
        username: 'alice',
        is_self: true,
        share_watch_profile_in_household: true,
        watchlist_count: 4,
      },
      {
        user_id: 'u-bob',
        username: 'bob',
        is_self: false,
        share_watch_profile_in_household: true,
        watchlist_count: 3,
      },
    ]);
    mockGetMatchmakerOverlap.mockResolvedValue({
      participants: [],
      items: [CARD_ARRIVAL],
    });
    mockCreateMatchmakerRoom.mockResolvedValue({
      code: 'ABCD23',
      host_user_id: 'u-alice',
      created_at: '2027-01-01T00:00:00Z',
      closed: false,
      participants: [
        { user_id: 'u-alice', username: 'alice', is_host: true, votes_cast: 0 },
        { user_id: 'u-bob', username: 'bob', is_host: false, votes_cast: 0 },
      ],
      deck: [CARD_ARRIVAL],
      my_votes: {},
      matches: [],
    });
    mockVoteMatchmakerRoom.mockResolvedValue({
      code: 'ABCD23',
      host_user_id: 'u-alice',
      created_at: '2027-01-01T00:00:00Z',
      closed: false,
      participants: [
        { user_id: 'u-alice', username: 'alice', is_host: true, votes_cast: 1 },
        { user_id: 'u-bob', username: 'bob', is_host: false, votes_cast: 1 },
      ],
      deck: [CARD_ARRIVAL],
      my_votes: { 'movie:329865': 'yes' },
      matches: [
        {
          media_type: 'movie',
          tmdb_id: 329865,
          title: 'Arrival',
          year: 2016,
          poster_url: null,
          media_item_id: '10',
          is_available_now: true,
          matched_at: '2027-01-01T00:01:00Z',
        },
      ],
    });
    mockGetMatchmakerRoom.mockResolvedValue({
      code: 'ABCD23',
      host_user_id: 'u-alice',
      created_at: '2027-01-01T00:00:00Z',
      closed: false,
      participants: [],
      deck: [CARD_ARRIVAL],
      my_votes: { 'movie:329865': 'yes' },
      matches: [
        {
          media_type: 'movie',
          tmdb_id: 329865,
          title: 'Arrival',
          year: 2016,
          poster_url: null,
          media_item_id: '10',
          is_available_now: true,
          matched_at: '2027-01-01T00:01:00Z',
        },
      ],
    });

    const router = makeRouter();
    await router.push('/discover/matchmaker');
    await router.isReady();
    const wrapper = mount(MatchmakerView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    // Auto-selects sole peer Bob; Find Matches displays Arrival.
    const findBtn = wrapper.findAll('button').find((b) => b.text().includes('Find Matches'));
    await findBtn!.trigger('click');
    await flushPromises();
    expect(mockGetMatchmakerOverlap).toHaveBeenCalled();
    expect(wrapper.text()).toContain('Arrival');

    // Start Swipe Room & vote via ArrowRight keyboard shortcut.
    const startBtn = wrapper.findAll('button').find((b) => b.text().includes('Start Swipe Room'));
    await startBtn!.trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('ABCD23');

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', altKey: true }));
    await flushPromises();
    expect(mockVoteMatchmakerRoom).not.toHaveBeenCalled();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }));
    await flushPromises();
    expect(mockVoteMatchmakerRoom).toHaveBeenCalledWith('ABCD23', {
      media_type: 'movie',
      tmdb_id: 329865,
      choice: 'yes',
    });
    expect(wrapper.text()).toContain("It's a match: Arrival!");

    // Simulated SSE match event refreshes room state; transient error does NOT kick user out.
    const onMatched = sseHandlers.get('matchmaker.matched');
    expect(onMatched).toBeDefined();
    onMatched!({ room_code: 'ABCD23', title: 'Arrival' });
    await flushPromises();
    expect(mockGetMatchmakerRoom).toHaveBeenCalledWith('ABCD23');

    mockGetMatchmakerRoom.mockRejectedValueOnce(new Error('network blip'));
    const onUpdated = sseHandlers.get('matchmaker.room_updated');
    expect(onUpdated).toBeDefined();
    onUpdated!({ room_code: 'ABCD23', participant_count: 2, match_count: 1, closed: false });
    await flushPromises();
    expect(wrapper.text()).toContain('ABCD23');
    wrapper.unmount();
  });

  it('RewindView renders watch recap, period switch, Tastemaker score, and empty state', async () => {
    mockGetPersonalRewind
      .mockResolvedValueOnce({
        period: '2027',
        period_label: '2027',
        available_years: [2027, 2026],
        has_watch_history: true,
        total_hours: 12.5,
        titles_completed: 4,
        movies_completed: 2,
        episodes_completed: 8,
        total_plays: 10,
        format_mix: [{ label: '4K HDR', count: 3, pct: 75 }],
        top_genres: [{ name: 'Sci-Fi', count: 3 }],
        top_actor: { tmdb_person_id: 100, name: 'Cillian Murphy', profile_url: null, title_count: 2 },
        top_director: {
          tmdb_person_id: 525,
          name: 'Christopher Nolan',
          profile_url: null,
          title_count: 2,
        },
        fastest_binge: {
          media_item_id: '5',
          title: 'The Pitt',
          poster_url: null,
          episodes_watched: 6,
          span_days: 1,
          episodes_per_day: 6,
        },
        oldest_release: {
          media_item_id: '1',
          media_type: 'movie',
          title: 'Blade Runner',
          year: 1982,
          poster_url: null,
        },
        newest_release: {
          media_item_id: '5',
          media_type: 'series',
          title: 'The Pitt',
          year: 2025,
          poster_url: null,
        },
        tastemaker: {
          requests_fulfilled: 5,
          total_household_plays: 14,
          distinct_household_viewers: 3,
          top_crowd_pleaser: {
            media_item_id: '5',
            media_type: 'series',
            title: 'The Pitt',
            year: 2025,
            poster_url: null,
            distinct_viewers: 3,
            total_plays: 9,
          },
        },
      })
      .mockResolvedValueOnce({
        period: '2026',
        period_label: '2026',
        available_years: [2027, 2026],
        has_watch_history: false,
        total_hours: 0,
        titles_completed: 0,
        movies_completed: 0,
        episodes_completed: 0,
        total_plays: 0,
        format_mix: [],
        top_genres: [],
        top_actor: null,
        top_director: null,
        fastest_binge: null,
        oldest_release: null,
        newest_release: null,
        tastemaker: {
          requests_fulfilled: 0,
          total_household_plays: 0,
          distinct_household_viewers: 0,
          top_crowd_pleaser: null,
        },
      });

    const router = makeRouter();
    await router.push('/account/rewind');
    await router.isReady();
    const wrapper = mount(RewindView, { global: { plugins: [i18n, router] } });
    await flushPromises();

    expect(wrapper.text()).toContain('12.5');
    expect(wrapper.text()).toContain('Cillian Murphy');
    expect(wrapper.text()).toContain('Christopher Nolan');
    expect(wrapper.text()).toContain('4K HDR');
    expect(wrapper.text()).toContain('The Pitt');
    expect(wrapper.text()).toContain('14');

    const btn2026 = wrapper.findAll('button').find((b) => b.text().trim() === '2026');
    await btn2026!.trigger('click');
    await flushPromises();
    expect(mockGetPersonalRewind).toHaveBeenCalledWith('2026');
    expect(wrapper.text()).toContain('No watch history for this period yet');

    // Out-of-order period switch: slower older response must not overwrite newer selection.
    let resolveSlow!: (v: unknown) => void;
    let resolveFast!: (v: unknown) => void;
    mockGetPersonalRewind
      .mockImplementationOnce(() => new Promise((r) => { resolveSlow = r; }))
      .mockImplementationOnce(() => new Promise((r) => { resolveFast = r; }));

    const allBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'All Time');
    const monthBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Last 30 Days');
    await allBtn!.trigger('click');
    await monthBtn!.trigger('click');
    resolveFast({
      period: 'month',
      period_label: 'Last 30 Days',
      available_years: [2027, 2026],
      has_watch_history: true,
      total_hours: 3.0,
      titles_completed: 1,
      movies_completed: 1,
      episodes_completed: 0,
      total_plays: 1,
      format_mix: [],
      top_genres: [],
      top_actor: null,
      top_director: null,
      fastest_binge: null,
      oldest_release: null,
      newest_release: null,
      tastemaker: { requests_fulfilled: 0, total_household_plays: 0, distinct_household_viewers: 0, top_crowd_pleaser: null },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('3.0');
    resolveSlow({
      period: 'all',
      period_label: 'All Time',
      available_years: [2027, 2026],
      has_watch_history: true,
      total_hours: 999.0,
      titles_completed: 50,
      movies_completed: 50,
      episodes_completed: 0,
      total_plays: 50,
      format_mix: [],
      top_genres: [],
      top_actor: null,
      top_director: null,
      fastest_binge: null,
      oldest_release: null,
      newest_release: null,
      tastemaker: { requests_fulfilled: 0, total_household_plays: 0, distinct_household_viewers: 0, top_crowd_pleaser: null },
    });
    await flushPromises();
    expect(wrapper.text()).toContain('3.0');
    expect(wrapper.text()).not.toContain('999.0');
  });

  it('ProfileView toggles share_watch_profile_in_household and rolls back on failure', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-alice',
      username: 'alice',
      email: 'alice@example.com',
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    vi.spyOn(auth, 'loadProviders').mockResolvedValue(null);
    const prefs = usePreferencesStore();
    vi.spyOn(prefs, 'load').mockResolvedValue({});
    const setSpy = vi
      .spyOn(prefs, 'setSection')
      .mockResolvedValueOnce(false)
      .mockResolvedValueOnce(true);
    const restoreSpy = vi.spyOn(prefs, 'restoreSection');

    const router = makeRouter();
    await router.push('/account/profile');
    await router.isReady();
    const wrapper = mount(ProfileView, {
      global: {
        plugins: [i18n, router],
        stubs: {
          MobilePushAccountCard: true,
          MyListsSection: true,
          ChangePasswordCard: true,
          PersonalApiKeysCard: true,
          ActiveSessionsCard: true,
          PairDeviceModal: true,
        },
      },
    });
    await flushPromises();

    const checkbox = wrapper.find('input[aria-label="Share watch profile in Movie Night Matchmaker"]');
    expect((checkbox.element as HTMLInputElement).checked).toBe(true);

    // Failed save rolls back checkbox & calls restoreSection.
    await checkbox.setValue(false);
    await flushPromises();
    expect(setSpy).toHaveBeenCalledWith('share_watch_profile_in_household', false, true);
    expect(restoreSpy).toHaveBeenCalled();
    expect((checkbox.element as HTMLInputElement).checked).toBe(true);
    expect(wrapper.text()).toContain('Unable to save Matchmaker privacy preference.');

    // Successful save persists.
    await checkbox.setValue(false);
    await flushPromises();
    expect(wrapper.text()).toContain('Household Matchmaker sharing disabled.');
  });
});

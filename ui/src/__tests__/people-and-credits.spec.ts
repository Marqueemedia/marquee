import { beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import MediaHero from '@/components/media/MediaHero.vue';
import MediaCreditsStrip from '@/components/media/MediaCreditsStrip.vue';
import PersonView from '@/views/people/PersonView.vue';
import { useAuthStore } from '@/stores/auth';
import type { MediaCreditResponse, MediaItemDetailResponse } from '@/api/media';
import type { PersonDetailResponse } from '@/api/people';

const getPersonDetailMock = vi.fn();

vi.mock('@/api/people', () => ({
  getPersonDetail: (...args: unknown[]) => getPersonDetailMock(...args),
  searchPeople: vi.fn().mockResolvedValue([]),
  listLibraryPeople: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/media', () => ({
  lookupMedia: vi.fn().mockResolvedValue([]),
  upsertMovie: vi.fn().mockResolvedValue({ id: '99' }),
  upsertSeries: vi.fn().mockResolvedValue({ id: '99' }),
  refreshMediaMetadata: vi.fn().mockResolvedValue({}),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/targets', () => ({
  createTarget: vi.fn().mockResolvedValue({ summary: { id: '1' } }),
}));

vi.mock('@/api/routing', () => ({
  evaluateRouting: vi.fn().mockResolvedValue({ matched: false }),
}));

const sampleCredits: MediaCreditResponse[] = [
  {
    person_id: '10',
    tmdb_person_id: 1190668,
    name: 'Timothée Chalamet',
    profile_url: 'https://image.tmdb.org/t/p/w185/tim.jpg',
    credit_type: 'cast',
    department: 'Acting',
    job: null,
    character_name: 'Paul Atreides',
    billing_order: 0,
  },
  {
    person_id: '11',
    tmdb_person_id: 505710,
    name: 'Zendaya',
    profile_url: null,
    credit_type: 'cast',
    department: 'Acting',
    job: null,
    character_name: 'Chani',
    billing_order: 1,
  },
  {
    person_id: '12',
    tmdb_person_id: 137427,
    name: 'Denis Villeneuve',
    profile_url: 'https://image.tmdb.org/t/p/w185/dv.jpg',
    credit_type: 'crew',
    department: 'Directing',
    job: 'Director · Screenplay',
    character_name: null,
    billing_order: 0,
  },
  {
    person_id: '13',
    tmdb_person_id: 947,
    name: 'Hans Zimmer',
    profile_url: null,
    credit_type: 'crew',
    department: 'Sound',
    job: 'Composer',
    character_name: null,
    billing_order: 1,
  },
];

const sampleMovie: MediaItemDetailResponse = {
  id: '42',
  media_type: 'movie',
  title: 'Dune: Part Two',
  sort_title: 'dune part two',
  year: 2024,
  status: 'released',
  overview: 'Paul Atreides unites with Chani and the Fremen.',
  runtime_mins: 166,
  content_rating: 'PG-13',
  poster_url: null,
  backdrop_url: null,
  collection_id: null,
  collection_name: null,
  original_language: 'en',
  last_metadata_sync_at: '2026-01-02T00:00:00Z',
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-02T00:00:00Z',
  genres: [{ id: '1', name: 'Sci-Fi' }],
  ratings: [],
  credits: sampleCredits,
  external_ids: [{ provider: 'tmdb_movie', external_id: '693134' }],
  aliases: [],
  movie_details: {
    in_cinemas_date: '2024-02-27',
    digital_release_date: null,
    physical_release_date: null,
  },
  series_details: null,
  seasons: [],
};

const samplePersonDetail: PersonDetailResponse = {
  tmdb_id: 137427,
  person_id: '12',
  imdb_id: 'nm0898288',
  name: 'Denis Villeneuve',
  biography: 'Canadian filmmaker known for Dune, Arrival, and Blade Runner 2049.',
  birthday: '1967-10-03',
  deathday: null,
  place_of_birth: 'Trois-Rivières, Québec, Canada',
  known_for_department: 'Directing',
  profile_url: 'https://image.tmdb.org/t/p/w185/dv.jpg',
  in_library_count: 1,
  total_credits_count: 2,
  credits: [
    {
      tmdb_id: 693134,
      media_type: 'movie',
      title: 'Dune: Part Two',
      year: 2024,
      release_date: '2024-02-27',
      overview: 'Sequel to Dune.',
      poster_url: null,
      credit_type: 'crew',
      character_name: null,
      department: 'Directing',
      job: 'Director · Screenplay',
      vote_average: 8.3,
      popularity: 95,
      in_library: true,
      media_item_id: '42',
      library_id: '1',
      best_resolution: '2160p',
      best_hdr: 'DV',
      cutoff_met: true,
      monitored: true,
      has_file: true,
    },
    {
      tmdb_id: 329865,
      media_type: 'movie',
      title: 'Arrival',
      year: 2016,
      release_date: '2016-11-10',
      overview: 'First contact.',
      poster_url: null,
      credit_type: 'crew',
      character_name: null,
      department: 'Directing',
      job: 'Director',
      vote_average: 7.6,
      popularity: 70,
      in_library: false,
      media_item_id: null,
      library_id: null,
      best_resolution: null,
      best_hdr: null,
      cutoff_met: null,
      monitored: null,
      has_file: null,
    },
  ],
};

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: { template: '<div />' } },
      { path: '/media/:id', component: { template: '<div />' } },
      { path: '/person/:tmdbId', component: { template: '<div />' } },
      { path: '/search', component: { template: '<div />' } },
    ],
  });
}

describe('People, Hero Credits & Filmography UI', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    getPersonDetailMock.mockReset();
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['library.view', 'library.manage'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
  });

  it('MediaHero renders quiet Directed by link without duplicating Starring cast chips', async () => {
    const router = makeRouter();
    await router.push('/');
    await router.isReady();

    const wrapper = mount(MediaHero, {
      props: {
        media: sampleMovie,
        lifecycleTone: 'ok',
        lifecycleLabel: 'Cutoff Met',
        canManage: true,
      },
      global: { plugins: [router, i18n] },
    });

    expect(wrapper.text()).toContain('Directed by');
    expect(wrapper.text()).toContain('Denis Villeneuve');
    expect(wrapper.text()).not.toContain('Starring');
    expect(wrapper.text()).not.toContain('Timothée Chalamet');

    const links = wrapper.findAll('a').map((a) => a.attributes('href'));
    expect(links).toContain('/person/137427');
    expect(links).not.toContain('/person/1190668');
  });

  it('MediaCreditsStrip displays visual portrait cards and switches between Cast and Crew tabs', async () => {
    const router = makeRouter();
    await router.push('/');
    await router.isReady();

    const wrapper = mount(MediaCreditsStrip, {
      props: { credits: sampleCredits },
      global: { plugins: [router, i18n] },
    });

    // Defaults to Cast tab
    expect(wrapper.text()).toContain('Timothée Chalamet');
    expect(wrapper.text()).toContain('Paul Atreides');
    expect(wrapper.text()).not.toContain('Hans Zimmer');

    // Switch to Crew tab
    const crewTab = wrapper.findAll('button[role="tab"]').find((b) => b.text().includes('Crew'));
    expect(crewTab).toBeTruthy();
    await crewTab!.trigger('click');

    expect(wrapper.text()).toContain('Denis Villeneuve');
    expect(wrapper.text()).toContain('Director · Screenplay');
    expect(wrapper.text()).toContain('Hans Zimmer');
    expect(wrapper.text()).toContain('Composer');
  });

  it('PersonView displays both In Library and Not in Library filmography and filters cleanly', async () => {
    getPersonDetailMock.mockResolvedValueOnce(samplePersonDetail);
    const router = makeRouter();
    await router.push('/person/137427');
    await router.isReady();

    const wrapper = mount(PersonView, {
      props: { tmdbId: '137427' },
      global: { plugins: [router, i18n] },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('Denis Villeneuve');
    expect(wrapper.text()).toContain('1 in library');
    expect(wrapper.text()).toContain('Dune: Part Two');
    expect(wrapper.text()).toContain('2160p DV');
    expect(wrapper.text()).toContain('Arrival');
    expect(wrapper.text()).toContain('+ Add');

    // Filter to In Library only
    const inLibBtn = wrapper.findAll('button').find((b) => b.text().startsWith('In Library'));
    await inLibBtn!.trigger('click');
    const gridAfterInLib = wrapper.find('.grid').text();
    expect(gridAfterInLib).toContain('Dune: Part Two');
    expect(gridAfterInLib).not.toContain('Arrival');

    // Filter to Not in Library only
    const missingBtn = wrapper.findAll('button').find((b) => b.text().startsWith('Not in Library'));
    await missingBtn!.trigger('click');
    const gridAfterMissing = wrapper.find('.grid').text();
    expect(gridAfterMissing).not.toContain('Dune: Part Two');
    expect(gridAfterMissing).toContain('Arrival');
  });
});

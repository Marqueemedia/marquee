/**
 * Vitest unit tests for Native Subtitles settings UI (`SubtitlesSettingsView`).
 */
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { i18n } from '@/i18n';
import SubtitlesSettingsView from '@/views/settings/SubtitlesSettingsView.vue';
import { useAuthStore } from '@/stores/auth';

const mockRunSweep = vi.fn().mockResolvedValue({ job_id: '101' });
const mockRunBackfill = vi.fn().mockResolvedValue({ job_id: '102' });

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn().mockResolvedValue([
    { id: '1', name: 'Movies', media_type: 'movie', root_folders: [] },
  ]),
}));

vi.mock('@/api/subtitles', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/subtitles')>();
  return {
    ...actual,
    listSubtitleProviders: vi.fn().mockResolvedValue([
      {
        id: 1,
        name: 'OpenSubs',
        provider_type: 'opensubtitles',
        enabled: true,
        priority: 10,
        base_url: 'https://api.opensubtitles.com/api/v1',
        username: null,
        has_api_key: true,
        has_password: false,
        allow_insecure_tls: false,
        consecutive_failures: 0,
        backoff_until: null,
        quota_remaining: 0,
        quota_reset_at: new Date(Date.now() + 3600_000).toISOString(),
        last_error: 'Daily quota exhausted',
        capabilities: {
          default_base_url: 'https://api.opensubtitles.com/api/v1',
          requires_api_key: true,
          supports_user_login: true,
          supports_movies: true,
          supports_tv: true,
          supports_anime: true,
          supports_moviehash: true,
          supports_forced: true,
          default_rps: 5,
          restricted_languages: [],
        },
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
      {
        id: 2,
        name: 'Jimaku',
        provider_type: 'jimaku',
        enabled: true,
        priority: 20,
        base_url: 'https://jimaku.cc/api',
        username: null,
        has_api_key: true,
        has_password: false,
        allow_insecure_tls: false,
        consecutive_failures: 0,
        backoff_until: null,
        quota_remaining: null,
        quota_reset_at: null,
        last_error: null,
        capabilities: {
          default_base_url: 'https://jimaku.cc/api',
          requires_api_key: true,
          supports_user_login: false,
          supports_movies: true,
          supports_tv: false,
          supports_anime: true,
          supports_moviehash: false,
          supports_forced: false,
          default_rps: 1,
          restricted_languages: ['ja'],
        },
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    ]),
    listSubtitleProfiles: vi.fn().mockResolvedValue([
      {
        id: 1,
        name: 'English Default',
        ignore_embedded_pgs: true,
        auto_sync_timing: true,
        strip_sdh_when_standard: false,
        upgrade_until_score: 100,
        upgrade_window_days: 30,
        hi_tag_style: 'sdh',
        mark_default_flag: false,
        utf8_bom: false,
        items: [
          {
            id: 1,
            language: 'en',
            forced: false,
            hearing_impaired: 'exclude',
            only_when_audio_mismatch: true,
            min_score: 70,
          },
        ],
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      },
    ]),
    listSubtitleAssignments: vi.fn().mockResolvedValue([]),
    listSubtitleHistory: vi.fn().mockResolvedValue([]),
    listSubtitleBlocklist: vi.fn().mockResolvedValue([]),
    runSubtitleBacklogSweep: () => mockRunSweep(),
    runSubtitleInventoryBackfill: (libId?: string | null) => mockRunBackfill(libId),
  };
});

describe('SubtitlesSettingsView', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      roles: ['Admin'],
      permissions: ['system.settings', 'library.view', 'library.manage'],
      read_only_mode: false,
    };
    mockRunSweep.mockClear();
    mockRunBackfill.mockClear();
  });

  it('renders providers with quota warning and Jimaku ja-only badge, profiles, and triggers jobs', async () => {
    const wrapper = mount(SubtitlesSettingsView, {
      global: { plugins: [i18n] },
    });
    await flushPromises();

    expect(wrapper.findAll('[data-subtitle-provider-row]').length).toBe(2);
    expect(wrapper.find('[data-subtitle-quota-warning]').exists()).toBe(true);
    expect(wrapper.find('[data-subtitle-ja-badge]').text()).toContain('ja only');

    // Switch to Profiles tab.
    await wrapper.findAll('button').find((b) => b.text() === 'Profiles')!.trigger('click');
    await flushPromises();
    expect(wrapper.findAll('[data-subtitle-profile-row]').length).toBe(1);
    expect(wrapper.text()).toContain('English Default');

    // Switch to Libraries & Jobs tab and trigger sweep + backfill.
    await wrapper.findAll('button').find((b) => b.text() === 'Libraries & Jobs')!.trigger('click');
    await flushPromises();
    await wrapper.find('[data-subtitle-sweep-btn]').trigger('click');
    await flushPromises();
    expect(mockRunSweep).toHaveBeenCalledTimes(1);

    await wrapper.find('[data-subtitle-backfill-btn]').trigger('click');
    await flushPromises();
    expect(mockRunBackfill).toHaveBeenCalledWith(null);
  });
});

/**
 * Composable for metadata provider settings state, validation, connectivity tests, and sync triggers.
 *
 * Shared by `MetadataSettingsView.vue` and the guided `SetupView.vue` wizard to load/save TMDB,
 * TVDB, TVmaze, and MDBList configuration without exposing stored secret keys.
 */
import { reactive, ref } from 'vue';
import {
  getMetadataSettings,
  putMetadataSettings,
  syncAnimeMappings,
  syncImdbRatings,
  syncMdbListRatings,
  testMdbList,
  testTmdb,
  testTvMaze,
  testTvdb,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';

/**
 * Shared metadata provider settings state & actions used by both
 * `MetadataSettingsView.vue` and the guided `SetupView.vue` wizard.
 */
export function useMetadataSettingsForm() {
  const loading = ref(false);
  const saving = ref(false);
  const testing = ref<string | null>(null);
  const error = ref('');
  const feedback = ref('');

  const hasTmdbKey = ref(false);
  const hasTvdbKey = ref(false);
  const hasTvdbPin = ref(false);
  const hasMdbListKey = ref(false);

  const savedBaseline = ref({
    language: 'en-US',
    region: 'US',
    prefer_english_titles: true,
    include_adult: false,
    default_episode_ordering: 'tmdb_aired',
    anime_mapping_sync_enabled: true,
    imdb_ratings_sync_enabled: false,
    tvmaze_enabled: true,
    tmdb_base_url: '',
    tvdb_base_url: '',
    mdblist_base_url: '',
    mdblist_ratings_sync_enabled: false,
    mdblist_daily_request_budget: 500,
    mdblist_ratings_ttl_days: 14,
  });

  const form = reactive({
    tmdb_api_key: '',
    tvdb_api_key: '',
    tvdb_pin: '',
    mdblist_api_key: '',
    language: 'en-US',
    region: 'US',
    prefer_english_titles: true,
    include_adult: false,
    default_episode_ordering: 'tmdb_aired',
    anime_mapping_sync_enabled: true,
    imdb_ratings_sync_enabled: false,
    tvmaze_enabled: true,
    tmdb_base_url: '',
    tvdb_base_url: '',
    mdblist_base_url: '',
    mdblist_ratings_sync_enabled: false,
    mdblist_daily_request_budget: 500,
    mdblist_ratings_ttl_days: 14,
  });

  async function load(): Promise<void> {
    loading.value = true;
    error.value = '';
    try {
      const m = await getMetadataSettings();
      hasTmdbKey.value = m.has_tmdb_api_key;
      hasTvdbKey.value = m.has_tvdb_api_key;
      hasTvdbPin.value = m.has_tvdb_pin;
      hasMdbListKey.value = m.has_mdblist_api_key;
      form.language = m.language;
      form.region = m.region;
      form.prefer_english_titles = m.prefer_english_titles;
      form.include_adult = m.include_adult;
      form.default_episode_ordering = m.default_episode_ordering;
      form.anime_mapping_sync_enabled = m.anime_mapping_sync_enabled;
      form.imdb_ratings_sync_enabled = m.imdb_ratings_sync_enabled ?? false;
      form.tvmaze_enabled = m.tvmaze_enabled;
      form.tmdb_base_url = m.tmdb_base_url;
      form.tvdb_base_url = m.tvdb_base_url;
      form.mdblist_base_url = m.mdblist_base_url ?? '';
      form.mdblist_ratings_sync_enabled = m.mdblist_ratings_sync_enabled ?? false;
      form.mdblist_daily_request_budget = m.mdblist_daily_request_budget ?? 500;
      form.mdblist_ratings_ttl_days = m.mdblist_ratings_ttl_days ?? 14;
      savedBaseline.value = {
        language: m.language,
        region: m.region,
        prefer_english_titles: m.prefer_english_titles,
        include_adult: m.include_adult,
        default_episode_ordering: m.default_episode_ordering,
        anime_mapping_sync_enabled: m.anime_mapping_sync_enabled,
        imdb_ratings_sync_enabled: m.imdb_ratings_sync_enabled ?? false,
        tvmaze_enabled: m.tvmaze_enabled,
        tmdb_base_url: m.tmdb_base_url,
        tvdb_base_url: m.tvdb_base_url,
        mdblist_base_url: m.mdblist_base_url ?? '',
        mdblist_ratings_sync_enabled: m.mdblist_ratings_sync_enabled ?? false,
        mdblist_daily_request_budget: m.mdblist_daily_request_budget ?? 500,
        mdblist_ratings_ttl_days: m.mdblist_ratings_ttl_days ?? 14,
      };
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
      form.mdblist_api_key = '';
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to load metadata settings.';
    } finally {
      loading.value = false;
    }
  }

  async function save(overrides?: {
    clear_tmdb_key?: boolean;
    clear_tvdb_key?: boolean;
    clear_tvdb_pin?: boolean;
    clear_mdblist_key?: boolean;
  }): Promise<boolean> {
    saving.value = true;
    error.value = '';
    feedback.value = '';
    try {
      const saved = await putMetadataSettings({
        language: form.language.trim() || 'en-US',
        region: form.region.trim() || 'US',
        prefer_english_titles: form.prefer_english_titles,
        include_adult: form.include_adult,
        default_episode_ordering: form.default_episode_ordering,
        anime_mapping_sync_enabled: form.anime_mapping_sync_enabled,
        imdb_ratings_sync_enabled: form.imdb_ratings_sync_enabled,
        tvmaze_enabled: form.tvmaze_enabled,
        tmdb_base_url: form.tmdb_base_url.trim(),
        tvdb_base_url: form.tvdb_base_url.trim(),
        mdblist_base_url: form.mdblist_base_url.trim(),
        mdblist_ratings_sync_enabled: form.mdblist_ratings_sync_enabled,
        mdblist_daily_request_budget: Number(form.mdblist_daily_request_budget) || 500,
        mdblist_ratings_ttl_days: Number(form.mdblist_ratings_ttl_days) || 14,
        tmdb_api_key: overrides?.clear_tmdb_key ? '' : form.tmdb_api_key.trim() || undefined,
        tvdb_api_key: overrides?.clear_tvdb_key ? '' : form.tvdb_api_key.trim() || undefined,
        tvdb_pin: overrides?.clear_tvdb_pin ? '' : form.tvdb_pin.trim() || undefined,
        mdblist_api_key: overrides?.clear_mdblist_key
          ? ''
          : form.mdblist_api_key.trim() || undefined,
      });
      hasTmdbKey.value = saved.has_tmdb_api_key;
      hasTvdbKey.value = saved.has_tvdb_api_key;
      hasTvdbPin.value = saved.has_tvdb_pin;
      hasMdbListKey.value = saved.has_mdblist_api_key;
      savedBaseline.value = {
        language: saved.language,
        region: saved.region,
        prefer_english_titles: saved.prefer_english_titles,
        include_adult: saved.include_adult,
        default_episode_ordering: saved.default_episode_ordering,
        anime_mapping_sync_enabled: saved.anime_mapping_sync_enabled,
        imdb_ratings_sync_enabled: saved.imdb_ratings_sync_enabled ?? false,
        tvmaze_enabled: saved.tvmaze_enabled,
        tmdb_base_url: saved.tmdb_base_url,
        tvdb_base_url: saved.tvdb_base_url,
        mdblist_base_url: saved.mdblist_base_url ?? '',
        mdblist_ratings_sync_enabled: saved.mdblist_ratings_sync_enabled ?? false,
        mdblist_daily_request_budget: saved.mdblist_daily_request_budget ?? 500,
        mdblist_ratings_ttl_days: saved.mdblist_ratings_ttl_days ?? 14,
      };
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
      form.mdblist_api_key = '';
      feedback.value = 'Metadata provider settings saved.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to save metadata settings.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  async function clearSecret(kind: 'tmdb' | 'tvdb' | 'tvdb_pin' | 'mdblist'): Promise<boolean> {
    saving.value = true;
    error.value = '';
    feedback.value = '';
    try {
      const base = savedBaseline.value;
      const saved = await putMetadataSettings({
        ...base,
        tmdb_api_key: kind === 'tmdb' ? '' : undefined,
        tvdb_api_key: kind === 'tvdb' ? '' : undefined,
        tvdb_pin: kind === 'tvdb_pin' ? '' : undefined,
        mdblist_api_key: kind === 'mdblist' ? '' : undefined,
      });
      hasTmdbKey.value = saved.has_tmdb_api_key;
      hasTvdbKey.value = saved.has_tvdb_api_key;
      hasTvdbPin.value = saved.has_tvdb_pin;
      hasMdbListKey.value = saved.has_mdblist_api_key;
      if (kind === 'tmdb') form.tmdb_api_key = '';
      if (kind === 'tvdb') form.tvdb_api_key = '';
      if (kind === 'tvdb_pin') form.tvdb_pin = '';
      if (kind === 'mdblist') form.mdblist_api_key = '';
      feedback.value = 'Stored credential cleared.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to clear credential.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  async function runTest(provider: 'tmdb' | 'tvdb' | 'tvmaze' | 'mdblist'): Promise<boolean> {
    testing.value = provider;
    error.value = '';
    feedback.value = '';
    try {
      if (provider === 'tmdb') {
        const res = await testTmdb({
          api_key: form.tmdb_api_key.trim() || null,
          base_url: form.tmdb_base_url.trim() || null,
        });
        feedback.value = `TMDB OK (${res.latency_ms}ms).`;
      } else if (provider === 'tvdb') {
        const res = await testTvdb({
          api_key: form.tvdb_api_key.trim() || null,
          pin: form.tvdb_pin.trim() || null,
          base_url: form.tvdb_base_url.trim() || null,
        });
        feedback.value = `TVDB OK (${res.mode}, ${res.latency_ms}ms).`;
      } else if (provider === 'mdblist') {
        const res = await testMdbList({
          api_key: form.mdblist_api_key.trim() || null,
          base_url: form.mdblist_base_url.trim() || null,
        });
        const userPart = res.username ? `@${res.username}` : 'connected';
        const tierPart = res.is_supporter ? 'Supporter' : 'Free';
        const quotaPart =
          res.api_requests_remaining != null && res.api_requests_limit != null
            ? `, ${res.api_requests_remaining}/${res.api_requests_limit} remaining today`
            : '';
        feedback.value = `MDBList OK (${userPart}, ${tierPart}${quotaPart}, ${res.latency_ms}ms).`;
      } else {
        const res = await testTvMaze();
        feedback.value = `TVMaze OK (${res.latency_ms}ms).`;
      }
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : `${provider.toUpperCase()} test failed.`;
      return false;
    } finally {
      testing.value = null;
    }
  }

  async function handleSyncAnime(): Promise<void> {
    testing.value = 'anime';
    error.value = '';
    feedback.value = '';
    try {
      const res = await syncAnimeMappings();
      feedback.value = `Anime mapping sync queued (job #${res.job_id}).`;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Anime mapping sync failed.';
    } finally {
      testing.value = null;
    }
  }

  async function handleSyncImdbRatings(): Promise<void> {
    testing.value = 'imdb';
    error.value = '';
    feedback.value = '';
    try {
      const res = await syncImdbRatings();
      feedback.value = `IMDb ratings sync queued (job #${res.job_id}).`;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'IMDb ratings sync failed.';
    } finally {
      testing.value = null;
    }
  }

  async function handleSyncMdbListRatings(): Promise<void> {
    testing.value = 'mdblist_ratings';
    error.value = '';
    feedback.value = '';
    try {
      const res = await syncMdbListRatings();
      feedback.value = `MDBList ratings sync queued (job #${res.job_id}).`;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'MDBList ratings sync failed.';
    } finally {
      testing.value = null;
    }
  }

  return {
    loading,
    saving,
    testing,
    error,
    feedback,
    hasTmdbKey,
    hasTvdbKey,
    hasTvdbPin,
    hasMdbListKey,
    form,
    load,
    save,
    clearSecret,
    runTest,
    handleSyncAnime,
    handleSyncImdbRatings,
    handleSyncMdbListRatings,
  };
}

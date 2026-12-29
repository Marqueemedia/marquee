/**
 * Composable for metadata provider settings state, validation, connectivity tests, and sync triggers.
 *
 * Shared by `MetadataSettingsView.vue` and the guided `SetupView.vue` wizard to load/save TMDB,
 * TVDB, and TVmaze configuration without exposing stored secret keys.
 */
import { reactive, ref } from 'vue';
import {
  getMetadataSettings,
  putMetadataSettings,
  syncAnimeMappings,
  syncImdbRatings,
  testTmdb,
  testTvMaze,
  testTvdb,
} from '@/api/settings';
import { ApiClientError } from '@/lib/api';

export function useMetadataSettingsForm() {
  const loading = ref(false);
  const saving = ref(false);
  const testing = ref<string | null>(null);
  const error = ref('');
  const feedback = ref('');

  const hasTmdbKey = ref(false);
  const hasTvdbKey = ref(false);
  const hasTvdbPin = ref(false);
  const relayAvailable = ref(false);
  const tmdbMode = ref<string>('disabled');
  const tvdbMode = ref<string>('disabled');

  const savedBaseline = ref({
    use_marquee_relay: true,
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
    trakt_base_url: '',
    trakt_client_id: '',
    artwork_cache_enabled: true,
    artwork_cache_season_posters: true,
    artwork_cache_max_mb: 0,
  });

  const form = reactive({
    use_marquee_relay: true,
    tmdb_api_key: '',
    tvdb_api_key: '',
    tvdb_pin: '',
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
    artwork_cache_enabled: true,
    artwork_cache_season_posters: true,
    artwork_cache_max_mb: 0,
  });

  async function load(): Promise<void> {
    loading.value = true;
    error.value = '';
    try {
      const m = await getMetadataSettings();
      hasTmdbKey.value = m.has_tmdb_api_key;
      hasTvdbKey.value = m.has_tvdb_api_key;
      hasTvdbPin.value = m.has_tvdb_pin;
      relayAvailable.value = m.relay_available ?? false;
      tmdbMode.value = m.tmdb_mode ?? (m.has_tmdb_api_key ? 'api_key' : 'disabled');
      tvdbMode.value = m.tvdb_mode ?? (m.has_tvdb_api_key ? 'api_key' : 'disabled');
      form.use_marquee_relay = m.use_marquee_relay ?? true;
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
      form.artwork_cache_enabled = m.artwork_cache_enabled ?? true;
      form.artwork_cache_season_posters = m.artwork_cache_season_posters ?? true;
      form.artwork_cache_max_mb = m.artwork_cache_max_mb ?? 0;
      savedBaseline.value = {
        use_marquee_relay: m.use_marquee_relay ?? true,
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
        trakt_base_url: m.trakt_base_url ?? '',
        trakt_client_id: m.trakt_client_id ?? '',
        artwork_cache_enabled: m.artwork_cache_enabled ?? true,
        artwork_cache_season_posters: m.artwork_cache_season_posters ?? true,
        artwork_cache_max_mb: m.artwork_cache_max_mb ?? 0,
      };
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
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
  }): Promise<boolean> {
    saving.value = true;
    error.value = '';
    feedback.value = '';
    try {
      const base = savedBaseline.value;
      const saved = await putMetadataSettings({
        ...base,
        use_marquee_relay: form.use_marquee_relay,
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
        artwork_cache_enabled: form.artwork_cache_enabled,
        artwork_cache_season_posters: form.artwork_cache_season_posters,
        artwork_cache_max_mb: Math.max(0, Math.min(1_048_576, Math.trunc(Number(form.artwork_cache_max_mb) || 0))),
        tmdb_api_key: overrides?.clear_tmdb_key ? '' : form.tmdb_api_key.trim() || undefined,
        tvdb_api_key: overrides?.clear_tvdb_key ? '' : form.tvdb_api_key.trim() || undefined,
        tvdb_pin: overrides?.clear_tvdb_pin ? '' : form.tvdb_pin.trim() || undefined,
      });
      applySavedResponse(saved);
      form.use_marquee_relay = saved.use_marquee_relay ?? true;
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
      feedback.value = 'Metadata provider settings saved.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to save metadata settings.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  function applySavedResponse(saved: Awaited<ReturnType<typeof putMetadataSettings>>): void {
    hasTmdbKey.value = saved.has_tmdb_api_key;
    hasTvdbKey.value = saved.has_tvdb_api_key;
    hasTvdbPin.value = saved.has_tvdb_pin;
    relayAvailable.value = saved.relay_available ?? false;
    tmdbMode.value = saved.tmdb_mode ?? (saved.has_tmdb_api_key ? 'api_key' : 'disabled');
    tvdbMode.value = saved.tvdb_mode ?? (saved.has_tvdb_api_key ? 'api_key' : 'disabled');
    savedBaseline.value = {
      use_marquee_relay: saved.use_marquee_relay ?? true,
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
      trakt_base_url: saved.trakt_base_url ?? '',
      trakt_client_id: saved.trakt_client_id ?? '',
      artwork_cache_enabled: saved.artwork_cache_enabled ?? true,
      artwork_cache_season_posters: saved.artwork_cache_season_posters ?? true,
      artwork_cache_max_mb: saved.artwork_cache_max_mb ?? 0,
    };
  }

  async function saveSection(
    section: 'tmdb' | 'tvdb' | 'preferences' | 'artwork' | 'toggle',
    toggleField?:
      | 'use_marquee_relay'
      | 'tvmaze_enabled'
      | 'anime_mapping_sync_enabled'
      | 'imdb_ratings_sync_enabled'
      | 'artwork_cache_enabled'
      | 'artwork_cache_season_posters',
  ): Promise<boolean> {
    saving.value = true;
    error.value = '';
    feedback.value = '';
    try {
      const base = savedBaseline.value;
      const payload: Parameters<typeof putMetadataSettings>[0] = { ...base };
      if (section === 'tmdb') {
        payload.tmdb_base_url = form.tmdb_base_url.trim();
        payload.tmdb_api_key = form.tmdb_api_key.trim() || undefined;
      } else if (section === 'tvdb') {
        payload.tvdb_base_url = form.tvdb_base_url.trim();
        payload.tvdb_api_key = form.tvdb_api_key.trim() || undefined;
        payload.tvdb_pin = form.tvdb_pin.trim() || undefined;
        payload.default_episode_ordering = form.default_episode_ordering;
      } else if (section === 'preferences') {
        payload.language = form.language.trim() || 'en-US';
        payload.region = form.region.trim() || 'US';
        payload.prefer_english_titles = form.prefer_english_titles;
        payload.include_adult = form.include_adult;
        payload.default_episode_ordering = form.default_episode_ordering;
      } else if (section === 'artwork') {
        payload.artwork_cache_enabled = form.artwork_cache_enabled;
        payload.artwork_cache_season_posters = form.artwork_cache_season_posters;
        payload.artwork_cache_max_mb = Math.max(
          0,
          Math.min(1_048_576, Math.trunc(Number(form.artwork_cache_max_mb) || 0)),
        );
      } else if (section === 'toggle' && toggleField) {
        payload[toggleField] = form[toggleField];
      }

      const saved = await putMetadataSettings(payload);
      applySavedResponse(saved);
      if (section === 'tmdb') {
        form.tmdb_api_key = '';
      } else if (section === 'tvdb') {
        form.tvdb_api_key = '';
        form.tvdb_pin = '';
      } else if (section === 'artwork') {
        form.artwork_cache_enabled = saved.artwork_cache_enabled ?? true;
        form.artwork_cache_season_posters = saved.artwork_cache_season_posters ?? true;
        form.artwork_cache_max_mb = saved.artwork_cache_max_mb ?? 0;
      } else if (section === 'toggle' && toggleField === 'use_marquee_relay') {
        form.use_marquee_relay = saved.use_marquee_relay ?? true;
      }
      feedback.value = 'Metadata provider settings saved.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to save metadata settings.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  async function clearSecret(kind: 'tmdb' | 'tvdb' | 'tvdb_pin'): Promise<boolean> {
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
      });
      applySavedResponse(saved);
      if (kind === 'tmdb') form.tmdb_api_key = '';
      if (kind === 'tvdb') form.tvdb_api_key = '';
      if (kind === 'tvdb_pin') form.tvdb_pin = '';
      feedback.value = 'Stored credential cleared.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to clear credential.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  async function runTest(provider: 'tmdb' | 'tvdb' | 'tvmaze'): Promise<boolean> {
    testing.value = provider;
    error.value = '';
    feedback.value = '';
    try {
      if (provider === 'tmdb') {
        const res = await testTmdb({
          api_key: form.tmdb_api_key.trim() || null,
          base_url: form.tmdb_base_url.trim() || null,
        });
        feedback.value = `TMDB OK (${res.token_type}, ${res.latency_ms}ms).`;
      } else if (provider === 'tvdb') {
        const res = await testTvdb({
          api_key: form.tvdb_api_key.trim() || null,
          pin: form.tvdb_pin.trim() || null,
          base_url: form.tvdb_base_url.trim() || null,
        });
        feedback.value = `TVDB OK (${res.mode}, ${res.latency_ms}ms).`;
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

  return {
    loading,
    saving,
    testing,
    error,
    feedback,
    hasTmdbKey,
    hasTvdbKey,
    hasTvdbPin,
    relayAvailable,
    tmdbMode,
    tvdbMode,
    form,
    load,
    save,
    saveSection,
    clearSecret,
    runTest,
    handleSyncAnime,
    handleSyncImdbRatings,
  };
}

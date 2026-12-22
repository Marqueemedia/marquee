/**
 * Composable for metadata provider settings state, validation, connectivity tests, and sync triggers.
 *
 * Shared by `MetadataSettingsView.vue` and the guided `SetupView.vue` wizard to load/save TMDB,
 * TVDB, TVmaze, MDBList, and Trakt configuration without exposing stored secret keys.
 */
import { computed, reactive, ref } from 'vue';
import {
  getMetadataSettings,
  putMetadataSettings,
  syncAnimeMappings,
  syncImdbRatings,
  syncMdbListRatings,
  testMdbList,
  testTmdb,
  testTrakt,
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
  const hasMdbListKey = ref(false);
  const hasTraktSecret = ref(false);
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
  });

  const form = reactive({
    use_marquee_relay: true,
    tmdb_api_key: '',
    tvdb_api_key: '',
    tvdb_pin: '',
    mdblist_api_key: '',
    trakt_client_secret: '',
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
      hasTraktSecret.value = m.has_trakt_client_secret;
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
      form.mdblist_base_url = m.mdblist_base_url ?? '';
      form.mdblist_ratings_sync_enabled = m.mdblist_ratings_sync_enabled ?? false;
      form.mdblist_daily_request_budget = m.mdblist_daily_request_budget ?? 500;
      form.mdblist_ratings_ttl_days = m.mdblist_ratings_ttl_days ?? 14;
      form.trakt_base_url = m.trakt_base_url ?? '';
      form.trakt_client_id = m.trakt_client_id ?? '';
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
      };
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
      form.mdblist_api_key = '';
      form.trakt_client_secret = '';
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
    clear_trakt_secret?: boolean;
  }): Promise<boolean> {
    saving.value = true;
    error.value = '';
    feedback.value = '';
    try {
      const saved = await putMetadataSettings({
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
        mdblist_base_url: form.mdblist_base_url.trim(),
        mdblist_ratings_sync_enabled: form.mdblist_ratings_sync_enabled,
        mdblist_daily_request_budget: Number(form.mdblist_daily_request_budget) || 500,
        mdblist_ratings_ttl_days: Number(form.mdblist_ratings_ttl_days) || 14,
        trakt_base_url: form.trakt_base_url.trim(),
        trakt_client_id: form.trakt_client_id.trim(),
        tmdb_api_key: overrides?.clear_tmdb_key ? '' : form.tmdb_api_key.trim() || undefined,
        tvdb_api_key: overrides?.clear_tvdb_key ? '' : form.tvdb_api_key.trim() || undefined,
        tvdb_pin: overrides?.clear_tvdb_pin ? '' : form.tvdb_pin.trim() || undefined,
        mdblist_api_key: overrides?.clear_mdblist_key
          ? ''
          : form.mdblist_api_key.trim() || undefined,
        trakt_client_secret: overrides?.clear_trakt_secret
          ? ''
          : form.trakt_client_secret.trim() || undefined,
      });
      hasTmdbKey.value = saved.has_tmdb_api_key;
      hasTvdbKey.value = saved.has_tvdb_api_key;
      hasTvdbPin.value = saved.has_tvdb_pin;
      hasMdbListKey.value = saved.has_mdblist_api_key;
      hasTraktSecret.value = saved.has_trakt_client_secret;
      relayAvailable.value = saved.relay_available ?? false;
      tmdbMode.value = saved.tmdb_mode ?? (saved.has_tmdb_api_key ? 'api_key' : 'disabled');
      tvdbMode.value = saved.tvdb_mode ?? (saved.has_tvdb_api_key ? 'api_key' : 'disabled');
      form.use_marquee_relay = saved.use_marquee_relay ?? true;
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
      };
      form.tmdb_api_key = '';
      form.tvdb_api_key = '';
      form.tvdb_pin = '';
      form.mdblist_api_key = '';
      form.trakt_client_secret = '';
      feedback.value = 'Metadata provider settings saved.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to save metadata settings.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  const hasSavedTraktClientId = computed(() => Boolean(savedBaseline.value.trakt_client_id.trim()));

  function applySavedResponse(saved: Awaited<ReturnType<typeof putMetadataSettings>>): void {
    hasTmdbKey.value = saved.has_tmdb_api_key;
    hasTvdbKey.value = saved.has_tvdb_api_key;
    hasTvdbPin.value = saved.has_tvdb_pin;
    hasMdbListKey.value = saved.has_mdblist_api_key;
    hasTraktSecret.value = saved.has_trakt_client_secret;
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
    };
  }

  async function saveSection(
    section: 'tmdb' | 'tvdb' | 'mdblist' | 'trakt' | 'preferences' | 'toggle',
    toggleField?:
      | 'use_marquee_relay'
      | 'tvmaze_enabled'
      | 'anime_mapping_sync_enabled'
      | 'imdb_ratings_sync_enabled',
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
      } else if (section === 'mdblist') {
        payload.mdblist_base_url = form.mdblist_base_url.trim();
        payload.mdblist_ratings_sync_enabled = form.mdblist_ratings_sync_enabled;
        payload.mdblist_daily_request_budget = Number(form.mdblist_daily_request_budget) || 500;
        payload.mdblist_ratings_ttl_days = Number(form.mdblist_ratings_ttl_days) || 14;
        payload.mdblist_api_key = form.mdblist_api_key.trim() || undefined;
      } else if (section === 'trakt') {
        payload.trakt_base_url = form.trakt_base_url.trim();
        payload.trakt_client_id = form.trakt_client_id.trim();
        payload.trakt_client_secret = form.trakt_client_secret.trim() || undefined;
      } else if (section === 'preferences') {
        payload.language = form.language.trim() || 'en-US';
        payload.region = form.region.trim() || 'US';
        payload.prefer_english_titles = form.prefer_english_titles;
        payload.include_adult = form.include_adult;
        payload.default_episode_ordering = form.default_episode_ordering;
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
      } else if (section === 'mdblist') {
        form.mdblist_api_key = '';
      } else if (section === 'trakt') {
        form.trakt_client_secret = '';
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

  async function clearSecret(
    kind: 'tmdb' | 'tvdb' | 'tvdb_pin' | 'mdblist' | 'trakt_secret',
  ): Promise<boolean> {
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
        trakt_client_secret: kind === 'trakt_secret' ? '' : undefined,
      });
      hasTmdbKey.value = saved.has_tmdb_api_key;
      hasTvdbKey.value = saved.has_tvdb_api_key;
      hasTvdbPin.value = saved.has_tvdb_pin;
      hasMdbListKey.value = saved.has_mdblist_api_key;
      hasTraktSecret.value = saved.has_trakt_client_secret;
      relayAvailable.value = saved.relay_available ?? false;
      tmdbMode.value = saved.tmdb_mode ?? (saved.has_tmdb_api_key ? 'api_key' : 'disabled');
      tvdbMode.value = saved.tvdb_mode ?? (saved.has_tvdb_api_key ? 'api_key' : 'disabled');
      if (kind === 'tmdb') form.tmdb_api_key = '';
      if (kind === 'tvdb') form.tvdb_api_key = '';
      if (kind === 'tvdb_pin') form.tvdb_pin = '';
      if (kind === 'mdblist') form.mdblist_api_key = '';
      if (kind === 'trakt_secret') form.trakt_client_secret = '';
      feedback.value = 'Stored credential cleared.';
      return true;
    } catch (err) {
      error.value = err instanceof ApiClientError ? err.message : 'Failed to clear credential.';
      return false;
    } finally {
      saving.value = false;
    }
  }

  async function runTest(
    provider: 'tmdb' | 'tvdb' | 'tvmaze' | 'mdblist' | 'trakt',
  ): Promise<boolean> {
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
      } else if (provider === 'trakt') {
        const res = await testTrakt({
          client_id: form.trakt_client_id.trim() || null,
          client_secret: form.trakt_client_secret.trim() || null,
          base_url: form.trakt_base_url.trim() || null,
        });
        const oauthPart = res.has_client_secret
          ? 'OAuth Device Flow ready'
          : 'Public lists only (add Client Secret for OAuth)';
        feedback.value = `Trakt OK (${oauthPart}, ${res.latency_ms}ms).`;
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
    hasTraktSecret,
    hasSavedTraktClientId,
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
    handleSyncMdbListRatings,
  };
}

<script setup lang="ts">
/**
 * Metadata providers, catalog preferences, and local artwork cache settings view (`/settings/metadata`).
 * Orchestrates `MetadataProvidersCard`, `MetadataPreferencesCard`, `ArtworkCacheCard`,
 * and TVDB/TMDB config modals across URL-synced tabs. Route requires `system.settings`.
 */
import { computed, onMounted, ref } from 'vue';
import { CheckCircle2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import ArtworkCacheCard from '@/components/settings/metadata/ArtworkCacheCard.vue';
import MetadataPreferencesCard from '@/components/settings/metadata/MetadataPreferencesCard.vue';
import MetadataProvidersCard from '@/components/settings/metadata/MetadataProvidersCard.vue';
import TmdbConfigModal from '@/components/settings/metadata/TmdbConfigModal.vue';
import TvdbConfigModal from '@/components/settings/metadata/TvdbConfigModal.vue';
import { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';
import { useSettingsTab } from '@/composables/useSettingsTab';

const METADATA_TAB_IDS = ['providers', 'preferences', 'artwork'] as const;
const activeTab = useSettingsTab<'providers' | 'preferences' | 'artwork'>(
  () => METADATA_TAB_IDS,
  'providers',
);
const tabs = computed(() => [
  { id: 'providers', label: 'Providers' },
  { id: 'preferences', label: 'Preferences' },
  { id: 'artwork', label: 'Artwork Cache' },
]);

const tmdbModalOpen = ref(false);
const tvdbModalOpen = ref(false);
const modalSaveError = ref('');
const pendingClearSecret = ref<'tmdb' | 'tvdb' | 'tvdb_pin' | null>(null);
const clearSecretError = ref<string | null>(null);
const artworkCardRef = ref<InstanceType<typeof ArtworkCacheCard> | null>(null);

const {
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
  saveSection,
  clearSecret,
  runTest,
  handleSyncAnime,
  handleSyncImdbRatings,
} = useMetadataSettingsForm();

const clearModalTitle = computed(() => {
  if (pendingClearSecret.value === 'tvdb') return 'Clear Stored TheTVDB API Key?';
  if (pendingClearSecret.value === 'tvdb_pin') return 'Clear Stored TheTVDB Subscriber PIN?';
  return 'Clear Stored TMDB Credential?';
});

const clearModalMessage = computed(() => {
  if (pendingClearSecret.value === 'tvdb') {
    return 'Remove the stored TheTVDB v4 API Key? If the Marquee Metadata Relay is enabled, TV & Anime metadata will automatically fall back to the relay.';
  }
  if (pendingClearSecret.value === 'tvdb_pin') {
    return 'Remove the stored TheTVDB Subscriber PIN? Your saved TheTVDB API Key will remain unchanged.';
  }
  return 'Remove the stored TMDB API Key / Read Token? If the Marquee Metadata Relay is enabled, Movie & Discover metadata will automatically fall back to the relay.';
});

function openTmdbModal(): void {
  modalSaveError.value = '';
  tmdbModalOpen.value = true;
}

function closeTmdbModal(): void {
  tmdbModalOpen.value = false;
  modalSaveError.value = '';
}

function openTvdbModal(): void {
  modalSaveError.value = '';
  tvdbModalOpen.value = true;
}

function closeTvdbModal(): void {
  tvdbModalOpen.value = false;
  modalSaveError.value = '';
}

async function handleSaveTmdb(payload: { apiKey: string; baseUrl: string }): Promise<void> {
  const prevKey = form.tmdb_api_key;
  const prevBaseUrl = form.tmdb_base_url;
  form.tmdb_api_key = payload.apiKey;
  form.tmdb_base_url = payload.baseUrl;
  modalSaveError.value = '';
  const ok = await saveSection('tmdb');
  if (ok) {
    tmdbModalOpen.value = false;
  } else {
    modalSaveError.value = error.value || 'Failed to save TMDB configuration.';
    error.value = '';
    form.tmdb_api_key = prevKey;
    form.tmdb_base_url = prevBaseUrl;
  }
}

async function handleSaveTvdb(payload: {
  apiKey: string;
  pin: string;
  baseUrl: string;
  setDefaultTvdbOrdering: boolean;
}): Promise<void> {
  const prevKey = form.tvdb_api_key;
  const prevPin = form.tvdb_pin;
  const prevBaseUrl = form.tvdb_base_url;
  const prevOrdering = form.default_episode_ordering;
  form.tvdb_api_key = payload.apiKey;
  form.tvdb_pin = payload.pin;
  form.tvdb_base_url = payload.baseUrl;
  if (payload.setDefaultTvdbOrdering) {
    form.default_episode_ordering = 'tvdb_aired';
  }
  modalSaveError.value = '';
  const ok = await saveSection('tvdb');
  if (ok) {
    tvdbModalOpen.value = false;
  } else {
    modalSaveError.value = error.value || 'Failed to save TheTVDB configuration.';
    error.value = '';
    form.tvdb_api_key = prevKey;
    form.tvdb_pin = prevPin;
    form.tvdb_base_url = prevBaseUrl;
    form.default_episode_ordering = prevOrdering;
  }
}

async function handleToggleSource(
  field:
    | 'use_marquee_relay'
    | 'tvmaze_enabled'
    | 'anime_mapping_sync_enabled'
    | 'imdb_ratings_sync_enabled',
): Promise<void> {
  const prev = form[field];
  form[field] = !prev;
  const ok = await saveSection('toggle', field);
  if (!ok) {
    form[field] = prev;
  }
}

function requestClearSecret(kind: 'tmdb' | 'tvdb' | 'tvdb_pin'): void {
  clearSecretError.value = null;
  pendingClearSecret.value = kind;
}

function closeClearModal(): void {
  pendingClearSecret.value = null;
  clearSecretError.value = null;
}

async function confirmClearSecret(): Promise<void> {
  if (!pendingClearSecret.value) return;
  clearSecretError.value = null;
  const ok = await clearSecret(pendingClearSecret.value);
  if (ok) {
    closeClearModal();
  } else {
    clearSecretError.value = error.value || 'Failed to clear stored credential.';
  }
}

async function handleSaveArtwork(): Promise<void> {
  const ok = await saveSection('artwork');
  if (ok) {
    await artworkCardRef.value?.loadArtworkStats();
  }
}

onMounted(() => {
  void load();
});
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      Manage TheTVDB (TV &amp; Anime), TMDB (Movies &amp; Discover), built-in Marquee Relay, enrichment sources, catalog defaults, and local artwork caching. API keys are encrypted at rest and never returned in plaintext.
    </p>

    <PageTabs v-model="activeTab" :tabs="tabs" aria-label="Metadata and artwork sections" />

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading metadata settings…</div>

    <template v-else-if="activeTab === 'providers'">
      <MetadataProvidersCard
        :relay-available="relayAvailable"
        :use-marquee-relay="form.use_marquee_relay"
        :tvdb-mode="tvdbMode"
        :tmdb-mode="tmdbMode"
        :has-tvdb-key="hasTvdbKey"
        :has-tmdb-key="hasTmdbKey"
        :tvdb-base-url="form.tvdb_base_url"
        :tmdb-base-url="form.tmdb_base_url"
        :tvmaze-enabled="form.tvmaze_enabled"
        :anime-mapping-sync-enabled="form.anime_mapping_sync_enabled"
        :imdb-ratings-sync-enabled="form.imdb_ratings_sync_enabled"
        :saving="saving"
        :testing="testing"
        @toggle-source="handleToggleSource"
        @open-tvdb="openTvdbModal"
        @open-tmdb="openTmdbModal"
        @test="runTest"
        @sync-anime="handleSyncAnime"
        @sync-imdb="handleSyncImdbRatings"
      />
      <DataAttributionsCard />
    </template>

    <MetadataPreferencesCard
      v-else-if="activeTab === 'preferences'"
      v-model:language="form.language"
      v-model:region="form.region"
      v-model:default-episode-ordering="form.default_episode_ordering"
      v-model:prefer-english-titles="form.prefer_english_titles"
      v-model:include-adult="form.include_adult"
      :saving="saving"
      @save="saveSection('preferences')"
    />

    <ArtworkCacheCard
      v-else
      ref="artworkCardRef"
      v-model:enabled="form.artwork_cache_enabled"
      v-model:season-posters="form.artwork_cache_season_posters"
      v-model:max-mb="form.artwork_cache_max_mb"
      :saving="saving"
      @save="handleSaveArtwork"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <TvdbConfigModal
      :open="tvdbModalOpen"
      :has-tvdb-key="hasTvdbKey"
      :has-tvdb-pin="hasTvdbPin"
      :initial-base-url="form.tvdb_base_url"
      :current-default-ordering="form.default_episode_ordering"
      :relay-active="relayAvailable && form.use_marquee_relay"
      :saving="saving"
      :save-error="modalSaveError"
      @close="closeTvdbModal"
      @save="handleSaveTvdb"
      @request-clear-key="requestClearSecret('tvdb')"
      @request-clear-pin="requestClearSecret('tvdb_pin')"
    />

    <TmdbConfigModal
      :open="tmdbModalOpen"
      :has-tmdb-key="hasTmdbKey"
      :initial-base-url="form.tmdb_base_url"
      :relay-active="relayAvailable && form.use_marquee_relay"
      :saving="saving"
      :save-error="modalSaveError"
      @close="closeTmdbModal"
      @save="handleSaveTmdb"
      @request-clear-key="requestClearSecret('tmdb')"
    />

    <ConfirmModal
      :open="pendingClearSecret !== null"
      :title="clearModalTitle"
      :message="clearModalMessage"
      confirm-label="Clear Credential"
      danger
      :busy="saving"
      :error="clearSecretError"
      @close="closeClearModal"
      @confirm="confirmClearSecret"
    />
  </div>
</template>

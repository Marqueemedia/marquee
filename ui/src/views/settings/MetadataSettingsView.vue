<script setup lang="ts">
/**
 * Metadata providers and rating/anime sync settings view (`/settings/metadata`).
 *
 * Delegates TheTVDB, TMDB, Marquee Relay, TVmaze, MDBList, and Trakt form state, connectivity
 * tests, and manual sync actions to `useMetadataSettingsForm` alongside `TvdbConfigModal` and
 * `TmdbConfigModal`. Route requires `system.settings`.
 */
import { computed, onMounted, ref } from 'vue';
import {
  CheckCircle2,
  Database,
  ExternalLink,
  Film,
  FlaskConical,
  Globe,
  Loader2,
  Pencil,
  Power,
  RefreshCw,
  Save,
  Sparkles,
  Star,
  Tv,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import TmdbConfigModal from '@/components/settings/metadata/TmdbConfigModal.vue';
import TvdbConfigModal from '@/components/settings/metadata/TvdbConfigModal.vue';
import { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';

const LANGUAGE_OPTIONS = [
  { value: 'en-US', label: 'English (US)' },
  { value: 'en-GB', label: 'English (UK)' },
  { value: 'de-DE', label: 'German (de-DE)' },
  { value: 'fr-FR', label: 'French (fr-FR)' },
  { value: 'es-ES', label: 'Spanish (es-ES)' },
  { value: 'es-MX', label: 'Spanish (es-MX)' },
  { value: 'it-IT', label: 'Italian (it-IT)' },
  { value: 'pt-BR', label: 'Portuguese (pt-BR)' },
  { value: 'nl-NL', label: 'Dutch (nl-NL)' },
  { value: 'ja-JP', label: 'Japanese (ja-JP)' },
  { value: 'ko-KR', label: 'Korean (ko-KR)' },
  { value: 'zh-CN', label: 'Chinese (zh-CN)' },
];

const REGION_OPTIONS = [
  { value: 'US', label: 'United States (US)' },
  { value: 'GB', label: 'United Kingdom (GB)' },
  { value: 'CA', label: 'Canada (CA)' },
  { value: 'AU', label: 'Australia (AU)' },
  { value: 'DE', label: 'Germany (DE)' },
  { value: 'FR', label: 'France (FR)' },
  { value: 'ES', label: 'Spain (ES)' },
  { value: 'IT', label: 'Italy (IT)' },
  { value: 'NL', label: 'Netherlands (NL)' },
  { value: 'JP', label: 'Japan (JP)' },
  { value: 'KR', label: 'South Korea (KR)' },
  { value: 'BR', label: 'Brazil (BR)' },
];

const tmdbModalOpen = ref(false);
const tvdbModalOpen = ref(false);
const pendingClearSecret = ref<'tmdb' | 'tvdb' | 'tvdb_pin' | 'mdblist' | 'trakt_secret' | null>(
  null,
);
const clearSecretError = ref<string | null>(null);

const {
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
  saveSection,
  clearSecret,
  runTest,
  handleSyncAnime,
  handleSyncImdbRatings,
  handleSyncMdbListRatings,
} = useMetadataSettingsForm();

function modeBadgeLabel(mode: string, fallbackDisabled: string): string {
  switch (mode) {
    case 'api_key':
      return 'Personal Key';
    case 'custom_relay':
      return 'Custom Relay';
    case 'relay':
      return 'Marquee Relay';
    default:
      return fallbackDisabled;
  }
}

const headerStatusSummary = computed(() => {
  const tvdbActive = tvdbMode.value !== 'disabled';
  const tmdbActive = tmdbMode.value !== 'disabled';
  if (tvdbActive && tmdbActive) return 'TheTVDB + TMDB active';
  if (tvdbActive) return 'TheTVDB active · TMDB off';
  if (tmdbActive) return 'TMDB active · TheTVDB off';
  return 'Metadata API key or relay required';
});

const clearModalTitle = computed(() => {
  if (pendingClearSecret.value === 'tvdb') return 'Clear Stored TheTVDB API Key?';
  if (pendingClearSecret.value === 'tvdb_pin') return 'Clear Stored TheTVDB Subscriber PIN?';
  if (pendingClearSecret.value === 'mdblist') return 'Clear Stored MDBList API Key?';
  if (pendingClearSecret.value === 'trakt_secret') return 'Clear Stored Trakt Client Secret?';
  return 'Clear Stored TMDB Credential?';
});

const clearModalMessage = computed(() => {
  if (pendingClearSecret.value === 'tvdb') {
    return 'Remove the stored TheTVDB v4 API Key? If the Marquee Metadata Relay is enabled, TV & Anime metadata will automatically fall back to the relay.';
  }
  if (pendingClearSecret.value === 'tvdb_pin') {
    return 'Remove the stored TheTVDB Subscriber PIN? Your saved TheTVDB API Key will remain unchanged.';
  }
  if (pendingClearSecret.value === 'mdblist') {
    return 'Remove the stored MDBList API Key? MDBList ratings sync and MDBList import lists will stop working until a new key is saved.';
  }
  if (pendingClearSecret.value === 'trakt_secret') {
    return 'Remove the stored Trakt Client Secret? Public Trakt charts will still work, but OAuth Device Flow for personal watchlists and private lists will be disabled.';
  }
  return 'Remove the stored TMDB API Key / Read Token? If the Marquee Metadata Relay is enabled, Movie & Discover metadata will automatically fall back to the relay.';
});

function openTmdbModal(): void {
  error.value = '';
  tmdbModalOpen.value = true;
}

function closeTmdbModal(): void {
  tmdbModalOpen.value = false;
  error.value = '';
}

function openTvdbModal(): void {
  error.value = '';
  tvdbModalOpen.value = true;
}

function closeTvdbModal(): void {
  tvdbModalOpen.value = false;
  error.value = '';
}

async function handleSaveTmdb(payload: { apiKey: string; baseUrl: string }): Promise<void> {
  const prevKey = form.tmdb_api_key;
  const prevBaseUrl = form.tmdb_base_url;
  form.tmdb_api_key = payload.apiKey;
  form.tmdb_base_url = payload.baseUrl;
  const ok = await saveSection('tmdb');
  if (ok) {
    tmdbModalOpen.value = false;
  } else {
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
  const ok = await saveSection('tvdb');
  if (ok) {
    tvdbModalOpen.value = false;
  } else {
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

function requestClearSecret(
  kind: 'tmdb' | 'tvdb' | 'tvdb_pin' | 'mdblist' | 'trakt_secret',
): void {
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

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 max-w-4xl min-w-0">
    <p class="text-sm text-muted">
      Manage TheTVDB (TV &amp; Anime), TMDB (Movies &amp; Discover), built-in Marquee Relay, enrichment sources, and global catalog metadata defaults. API keys are encrypted at rest and never returned in plaintext.
    </p>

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

    <template v-else>
      <!-- Metadata & Enrichment Provider Cards -->
      <section class="border border-border bg-card rounded-ui overflow-hidden">
        <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label inline-flex items-center gap-1.5">
            <Database class="h-3.5 w-3.5 shrink-0 text-accent" />
            <span>METADATA &amp; ENRICHMENT PROVIDERS</span>
          </span>
          <span class="font-mono text-[11px] text-muted">
            {{ headerStatusSummary }}
          </span>
        </header>

        <div class="p-4 space-y-3">
          <!-- Built-in Marquee Metadata Relay Toggle -->
          <div
            v-if="relayAvailable"
            class="rounded-ui border border-border bg-bg p-3.5 flex flex-wrap items-center justify-between gap-3"
          >
            <div class="flex items-start gap-2.5 min-w-0 flex-1">
              <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
                <Globe class="h-4 w-4" />
              </div>
              <div class="min-w-0 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-sm font-semibold text-fg">Marquee Metadata Relay</span>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                    :class="form.use_marquee_relay ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                  >
                    {{ form.use_marquee_relay ? 'Enabled' : 'Disabled' }}
                  </span>
                </div>
                <p class="text-xs text-muted">
                  Zero-configuration caching proxy for TheTVDB and TMDB metadata. Personal API keys or custom mirror URLs always take precedence when configured.
                </p>
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm shrink-0"
              :disabled="saving"
              @click="handleToggleSource('use_marquee_relay')"
            >
              <Power class="h-3.5 w-3.5" :class="form.use_marquee_relay ? 'text-ok' : 'text-muted'" />
              <span>{{ form.use_marquee_relay ? 'Disable Relay' : 'Enable Relay' }}</span>
            </button>
          </div>

          <!-- Primary TV & Anime: TheTVDB Card -->
          <div class="rounded-ui border border-border bg-bg p-4 space-y-2.5">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="flex items-start gap-2.5 min-w-0 flex-1">
                <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
                  <Tv class="h-4 w-4" />
                </div>
                <div class="min-w-0 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="text-sm font-semibold text-fg">TheTVDB</span>
                    <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
                      Primary · TV &amp; Anime
                    </span>
                    <span
                      class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                      :class="tvdbMode !== 'disabled' ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                    >
                      {{ modeBadgeLabel(tvdbMode, 'Optional') }}
                    </span>
                  </div>
                  <p class="text-xs text-muted">
                    Primary metadata, artwork, aired/absolute episode schedules, and incremental updates for TV Series &amp; Anime.
                  </p>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing) || saving || tvdbMode === 'disabled'"
                  @click="runTest('tvdb')"
                >
                  <Loader2 v-if="testing === 'tvdb'" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :class="tvdbMode === 'disabled' ? 'btn-primary' : ''"
                  :disabled="saving"
                  @click="openTvdbModal"
                >
                  <Pencil class="h-3.5 w-3.5" />
                  <span>{{ hasTvdbKey || form.tvdb_base_url ? 'Configure' : 'Set API Key' }}</span>
                </button>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-x-4 gap-y-1 pt-2 border-t border-border/60 text-[11px] font-mono text-muted min-w-0">
              <span class="min-w-0 break-all">
                Endpoint:
                <strong class="text-fg font-medium break-all">
                  {{
                    form.tvdb_base_url
                      ? form.tvdb_base_url
                      : tvdbMode === 'relay'
                        ? 'Marquee Metadata Relay (/v4)'
                        : 'Default (api4.thetvdb.com/v4)'
                  }}
                </strong>
              </span>
            </div>
          </div>

          <!-- Primary Movies & Discover: TMDB Card -->
          <div class="rounded-ui border border-border bg-bg p-4 space-y-2.5">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="flex items-start gap-2.5 min-w-0 flex-1">
                <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-ui bg-obi text-accent">
                  <Film class="h-4 w-4" />
                </div>
                <div class="min-w-0 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="text-sm font-semibold text-fg">TMDB</span>
                    <span class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip bg-accent/15 text-accent">
                      Primary · Movies &amp; Discover
                    </span>
                    <span
                      class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                      :class="tmdbMode !== 'disabled' ? 'bg-ok-soft text-ok' : 'bg-warn-soft text-warn'"
                    >
                      {{ modeBadgeLabel(tmdbMode, 'Not Configured') }}
                    </span>
                  </div>
                  <p class="text-xs text-muted">
                    Primary movie metadata, Discover shelves, collections, cast &amp; crew, and fallback TV metadata.
                  </p>
                </div>
              </div>

              <div class="flex flex-wrap items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing) || saving || tmdbMode === 'disabled'"
                  @click="runTest('tmdb')"
                >
                  <Loader2 v-if="testing === 'tmdb'" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :class="tmdbMode === 'disabled' ? 'btn-primary' : ''"
                  :disabled="saving"
                  @click="openTmdbModal"
                >
                  <Pencil class="h-3.5 w-3.5" />
                  <span>{{ hasTmdbKey || form.tmdb_base_url ? 'Configure' : 'Set API Key' }}</span>
                </button>
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-x-4 gap-y-1 pt-2 border-t border-border/60 text-[11px] font-mono text-muted min-w-0">
              <span class="min-w-0 break-all">
                Endpoint:
                <strong class="text-fg font-medium break-all">
                  {{
                    form.tmdb_base_url
                      ? form.tmdb_base_url
                      : tmdbMode === 'relay'
                        ? 'Marquee Metadata Relay (/3)'
                        : 'Default (api.themoviedb.org/3)'
                  }}
                </strong>
              </span>
            </div>
          </div>

          <!-- Built-in Free Enrichment Sources -->
          <div class="grid grid-cols-1 md:grid-cols-3 gap-3">
            <!-- TVMaze -->
            <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
              <div class="space-y-1.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2 min-w-0">
                    <Tv class="h-4 w-4 shrink-0 text-accent" />
                    <span class="text-xs font-semibold text-fg truncate">TVMaze</span>
                  </div>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                    :class="form.tvmaze_enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                  >
                    {{ form.tvmaze_enabled ? 'Active' : 'Disabled' }}
                  </span>
                </div>
                <p class="text-[11px] text-muted leading-relaxed">
                  TV air dates, networks, and fallback episode schedule. No API key required.
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5 pt-2 border-t border-border/60">
                <button
                  type="button"
                  class="btn btn-sm flex-1 justify-center"
                  :disabled="saving"
                  @click="handleToggleSource('tvmaze_enabled')"
                >
                  <Power class="h-3.5 w-3.5" :class="form.tvmaze_enabled ? 'text-ok' : 'text-muted'" />
                  <span>{{ form.tvmaze_enabled ? 'Disable' : 'Enable' }}</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing)"
                  @click="runTest('tvmaze')"
                >
                  <Loader2 v-if="testing === 'tvmaze'" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test</span>
                </button>
              </div>
            </div>

            <!-- Fribb Anime Mappings -->
            <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
              <div class="space-y-1.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2 min-w-0">
                    <Sparkles class="h-4 w-4 shrink-0 text-accent" />
                    <span class="text-xs font-semibold text-fg truncate">Anime Mappings</span>
                  </div>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                    :class="form.anime_mapping_sync_enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                  >
                    {{ form.anime_mapping_sync_enabled ? 'Auto-Sync' : 'Off' }}
                  </span>
                </div>
                <p class="text-[11px] text-muted leading-relaxed">
                  Fribb cross-ID mappings between TMDB, AniList, MAL, and AniDB.
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5 pt-2 border-t border-border/60">
                <button
                  type="button"
                  class="btn btn-sm flex-1 justify-center"
                  :disabled="saving"
                  @click="handleToggleSource('anime_mapping_sync_enabled')"
                >
                  <Power class="h-3.5 w-3.5" :class="form.anime_mapping_sync_enabled ? 'text-ok' : 'text-muted'" />
                  <span>{{ form.anime_mapping_sync_enabled ? 'Disable' : 'Enable' }}</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing)"
                  @click="handleSyncAnime"
                >
                  <Loader2 v-if="testing === 'anime'" class="h-3.5 w-3.5 animate-spin" />
                  <RefreshCw v-else class="h-3.5 w-3.5" />
                  <span>Sync</span>
                </button>
              </div>
            </div>

            <!-- IMDb Ratings -->
            <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
              <div class="space-y-1.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2 min-w-0">
                    <Star class="h-4 w-4 shrink-0 text-accent" />
                    <span class="text-xs font-semibold text-fg truncate">IMDb Ratings</span>
                  </div>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                    :class="form.imdb_ratings_sync_enabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                  >
                    {{ form.imdb_ratings_sync_enabled ? 'Weekly' : 'Off' }}
                  </span>
                </div>
                <p class="text-[11px] text-muted leading-relaxed">
                  Weekly sync of IMDb’s free public non-commercial ratings dataset (personal use).
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5 pt-2 border-t border-border/60">
                <button
                  type="button"
                  class="btn btn-sm flex-1 justify-center"
                  :disabled="saving"
                  @click="handleToggleSource('imdb_ratings_sync_enabled')"
                >
                  <Power class="h-3.5 w-3.5" :class="form.imdb_ratings_sync_enabled ? 'text-ok' : 'text-muted'" />
                  <span>{{ form.imdb_ratings_sync_enabled ? 'Disable' : 'Enable' }}</span>
                </button>
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing)"
                  @click="handleSyncImdbRatings"
                >
                  <Loader2 v-if="testing === 'imdb'" class="h-3.5 w-3.5 animate-spin" />
                  <RefreshCw v-else class="h-3.5 w-3.5" />
                  <span>Sync</span>
                </button>
              </div>
            </div>
          </div>

          <!-- MDBList Integration Card -->
          <div class="rounded-ui border border-border bg-bg p-4 space-y-3">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-sm font-semibold text-fg">MDBList</span>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                    :class="hasMdbListKey ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
                  >
                    {{ hasMdbListKey ? 'Configured' : 'Optional' }}
                  </span>
                </div>
                <p class="text-xs text-muted">
                  Powers Import Lists, custom Discover shelves, and aggregated Rotten Tomatoes, Metacritic, Letterboxd, and Trakt ratings.
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing) || (!hasMdbListKey && !form.mdblist_api_key.trim())"
                  @click="runTest('mdblist')"
                >
                  <Loader2 v-if="testing === 'mdblist'" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test</span>
                </button>
                <button
                  v-if="hasMdbListKey"
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing)"
                  @click="handleSyncMdbListRatings"
                >
                  <Loader2 v-if="testing === 'mdblist_ratings'" class="h-3.5 w-3.5 animate-spin" />
                  <RefreshCw v-else class="h-3.5 w-3.5" />
                  <span>Sync Ratings</span>
                </button>
                <button
                  v-if="hasMdbListKey"
                  type="button"
                  class="btn btn-sm text-err"
                  :disabled="saving"
                  @click="requestClearSecret('mdblist')"
                >
                  <span>Clear Key</span>
                </button>
              </div>
            </div>

            <div class="grid grid-cols-1 sm:grid-cols-3 gap-3 pt-1">
              <label class="block space-y-1 sm:col-span-2">
                <span class="micro-label">MDBList API Key</span>
                <input
                  v-model="form.mdblist_api_key"
                  type="password"
                  autocomplete="off"
                  class="field text-base sm:text-sm font-mono"
                  :placeholder="hasMdbListKey ? '•••••••• (saved — leave blank to keep)' : 'Paste key from mdblist.com/preferences'"
                />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Daily Ratings Budget</span>
                <input
                  v-model.number="form.mdblist_daily_request_budget"
                  type="number"
                  min="50"
                  max="50000"
                  class="field text-base sm:text-sm font-mono"
                />
              </label>
            </div>

            <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
              <div class="flex flex-wrap items-center gap-4">
                <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
                  <input
                    v-model="form.mdblist_ratings_sync_enabled"
                    type="checkbox"
                    class="accent-[var(--accent)]"
                  />
                  <span>Enable Daily Aggregated Ratings Sync</span>
                </label>
                <label class="inline-flex items-center gap-2 text-xs text-muted">
                  <span>Cache TTL (days):</span>
                  <input
                    v-model.number="form.mdblist_ratings_ttl_days"
                    type="number"
                    min="1"
                    max="90"
                    class="field w-20 text-base sm:text-sm font-mono py-1"
                  />
                </label>
              </div>
              <button type="button" class="btn btn-primary btn-sm" :disabled="saving" @click="saveSection('mdblist')">
                <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
                <Save v-else class="h-3.5 w-3.5" />
                <span>Save MDBList</span>
              </button>
            </div>
          </div>

          <!-- Trakt Integration Card -->
          <div class="rounded-ui border border-border bg-bg p-4 space-y-3">
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-sm font-semibold text-fg">Trakt</span>
                  <span
                    class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
                    :class="
                      hasSavedTraktClientId
                        ? hasTraktSecret
                          ? 'bg-ok-soft text-ok'
                          : 'bg-warn-soft text-warn'
                        : 'bg-obi text-muted'
                    "
                  >
                    {{
                      hasSavedTraktClientId
                        ? hasTraktSecret
                          ? 'OAuth Ready'
                          : 'Public Lists Only'
                        : 'Optional'
                    }}
                  </span>
                </div>
                <p class="text-xs text-muted">
                  Powers Trakt Import Lists (Trending, Popular, Anticipated, Box Office, Custom Lists, Watchlists, Recommendations) and per-user Trakt Watchlist sync via OAuth Device Code.
                  <a
                    href="https://trakt.tv/oauth/applications/new"
                    target="_blank"
                    rel="noopener noreferrer"
                    class="inline-flex items-center gap-0.5 text-accent hover:underline ml-1"
                  >
                    Create Trakt API App
                    <ExternalLink class="h-3 w-3" />
                  </a>
                </p>
              </div>
              <div class="flex flex-wrap items-center gap-1.5">
                <button
                  type="button"
                  class="btn btn-sm"
                  :disabled="Boolean(testing) || !form.trakt_client_id.trim()"
                  @click="runTest('trakt')"
                >
                  <Loader2 v-if="testing === 'trakt'" class="h-3.5 w-3.5 animate-spin" />
                  <FlaskConical v-else class="h-3.5 w-3.5" />
                  <span>Test</span>
                </button>
                <button
                  v-if="hasTraktSecret"
                  type="button"
                  class="btn btn-sm text-err"
                  :disabled="saving"
                  @click="requestClearSecret('trakt_secret')"
                >
                  <span>Clear Secret</span>
                </button>
              </div>
            </div>

            <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
              <label class="block space-y-1">
                <span class="micro-label">Trakt Client ID</span>
                <input
                  v-model="form.trakt_client_id"
                  type="text"
                  autocomplete="off"
                  class="field text-base sm:text-sm font-mono"
                  placeholder="Paste Client ID from trakt.tv/oauth/applications"
                />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Trakt Client Secret (for OAuth)</span>
                <input
                  v-model="form.trakt_client_secret"
                  type="password"
                  autocomplete="off"
                  class="field text-base sm:text-sm font-mono"
                  :placeholder="hasTraktSecret ? '•••••••• (saved — leave blank to keep)' : 'Required for private lists & Watchlists'"
                />
              </label>
            </div>

            <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
              <p class="text-[11px] text-muted">
                Redirect URI in Trakt app settings can be <code class="font-mono">urn:ietf:wg:oauth:2.0:oob</code> (Device Code flow requires no callback URL).
              </p>
              <button type="button" class="btn btn-primary btn-sm" :disabled="saving" @click="saveSection('trakt')">
                <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
                <Save v-else class="h-3.5 w-3.5" />
                <span>Save Trakt</span>
              </button>
            </div>
          </div>
        </div>
      </section>

      <!-- Catalog Preferences -->
      <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="saveSection('preferences')">
        <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label">CATALOG PREFERENCES</span>
        </header>

        <div class="p-4 space-y-4">
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Metadata Language</span>
              <select v-model="form.language" class="field text-base sm:text-sm">
                <option v-for="opt in LANGUAGE_OPTIONS" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Region</span>
              <select v-model="form.region" class="field text-base sm:text-sm">
                <option v-for="opt in REGION_OPTIONS" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Default Episode Ordering</span>
              <select v-model="form.default_episode_ordering" class="field text-base sm:text-sm">
                <option value="tvdb_aired">TVDB Aired</option>
                <option value="tmdb_aired">TMDB Aired</option>
                <option value="tmdb_episode_group">TMDB Episode Group</option>
                <option value="absolute">Absolute</option>
              </select>
            </label>
          </div>

          <div class="flex flex-wrap gap-4 pt-1">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.prefer_english_titles" type="checkbox" class="accent-[var(--accent)]" />
              <span>Prefer English Titles</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.include_adult" type="checkbox" class="accent-[var(--accent)]" />
              <span>Include Adult Content in Search</span>
            </label>
          </div>
        </div>

        <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
          <button type="submit" class="btn btn-primary" :disabled="saving">
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Preferences</span>
          </button>
        </footer>
      </form>
    </template>

    <DataAttributionsCard />

    <TvdbConfigModal
      :open="tvdbModalOpen"
      :has-tvdb-key="hasTvdbKey"
      :has-tvdb-pin="hasTvdbPin"
      :initial-base-url="form.tvdb_base_url"
      :current-default-ordering="form.default_episode_ordering"
      :relay-active="relayAvailable && form.use_marquee_relay"
      :saving="saving"
      :save-error="error"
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
      :save-error="error"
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

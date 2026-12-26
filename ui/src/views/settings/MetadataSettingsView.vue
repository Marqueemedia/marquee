<script setup lang="ts">
/**
 * Metadata providers and rating/anime sync settings view (`/settings/metadata`).
 *
 * Delegates TheTVDB, TMDB, Marquee Relay, and TVmaze form state, connectivity tests, and
 * manual sync actions to `useMetadataSettingsForm` alongside `TvdbConfigModal` and
 * `TmdbConfigModal`. Route requires `system.settings`.
 */
import { computed, onMounted, ref } from 'vue';
import {
  CheckCircle2,
  Database,
  Film,
  FlaskConical,
  Globe,
  Image,
  Loader2,
  Pencil,
  Power,
  RefreshCw,
  Save,
  Sparkles,
  Star,
  Trash2,
  Tv,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import TmdbConfigModal from '@/components/settings/metadata/TmdbConfigModal.vue';
import TvdbConfigModal from '@/components/settings/metadata/TvdbConfigModal.vue';
import {
  clearArtworkCache,
  getArtworkCacheStats,
  triggerArtworkSync,
  type ArtworkCacheStatsResponse,
} from '@/api/system';
import { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatNumber } from '@/lib/format';
import {
  METADATA_LANGUAGE_OPTIONS as LANGUAGE_OPTIONS,
  METADATA_REGION_OPTIONS as REGION_OPTIONS,
} from '@/lib/metadataOptions';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();
const tmdbModalOpen = ref(false);
const tvdbModalOpen = ref(false);
const pendingClearSecret = ref<'tmdb' | 'tvdb' | 'tvdb_pin' | null>(null);
const clearSecretError = ref<string | null>(null);
const artworkStats = ref<ArtworkCacheStatsResponse | null>(null);
const artworkBusy = ref<'sync' | 'clear' | null>(null);
const clearArtworkOpen = ref(false);
const clearArtworkError = ref<string | null>(null);
const canClearArtwork = computed(
  () => Boolean(auth.principal?.roles.includes('Admin')) && auth.canWrite,
);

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

async function loadArtworkStats(): Promise<void> {
  try {
    artworkStats.value = await getArtworkCacheStats();
  } catch {
    // Non-blocking: stats card degrades cleanly if unavailable.
  }
}

async function handleSaveArtwork(): Promise<void> {
  const ok = await saveSection('artwork');
  if (ok) {
    await loadArtworkStats();
  }
}

async function handleSyncArtwork(): Promise<void> {
  artworkBusy.value = 'sync';
  error.value = '';
  feedback.value = '';
  try {
    const res = await triggerArtworkSync();
    feedback.value = `Artwork cache sync queued (job #${res.job_id}).`;
    await loadArtworkStats();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Artwork cache sync failed.';
  } finally {
    artworkBusy.value = null;
  }
}

async function confirmClearArtwork(): Promise<void> {
  artworkBusy.value = 'clear';
  clearArtworkError.value = null;
  error.value = '';
  feedback.value = '';
  try {
    const res = await clearArtworkCache();
    clearArtworkOpen.value = false;
    feedback.value = `Cleared ${res.cleared_rows} cached artwork entries and queued rebuild.`;
    await loadArtworkStats();
  } catch (err) {
    clearArtworkError.value =
      err instanceof ApiClientError ? err.message : 'Failed to clear artwork cache.';
  } finally {
    artworkBusy.value = null;
  }
}

onMounted(() => {
  void load();
  void loadArtworkStats();
});
</script>

<template>
  <div class="space-y-4 min-w-0">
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

      <!-- Local Artwork Cache (MediaCover) -->
      <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="handleSaveArtwork">
        <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
          <span class="micro-label inline-flex items-center gap-1.5">
            <Image class="h-3.5 w-3.5 shrink-0 text-accent" />
            <span>LOCAL ARTWORK CACHE</span>
          </span>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
            :class="form.artwork_cache_enabled ? 'bg-ok-soft text-ok' : 'bg-card text-muted border border-border'"
          >
            {{ form.artwork_cache_enabled ? 'Enabled' : 'Disabled' }}
          </span>
        </header>

        <div class="p-4 space-y-4">
          <p class="text-xs text-muted">
            Caches posters, backdrops, banners, clearlogos, season posters, and collection artwork locally under <span class="font-mono text-fg">media_cover/</span> (JPEG &amp; alpha-preserving PNG) for fast offline UI loading and Radarr/Sonarr v3 <span class="font-mono text-fg">MediaCover</span> / <span class="font-mono text-fg">MediaCoverProxy</span> parity.
          </p>

          <div v-if="artworkStats" class="grid grid-cols-2 sm:grid-cols-4 gap-2.5">
            <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
              <div class="micro-label">CACHED</div>
              <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
                {{ formatNumber(artworkStats.cached_items) }}
              </div>
            </div>
            <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
              <div class="micro-label">PENDING</div>
              <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
                {{ formatNumber(artworkStats.pending_items) }}
              </div>
            </div>
            <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
              <div class="micro-label">FAILED</div>
              <div
                class="mt-0.5 font-mono text-base font-semibold tabular-nums"
                :class="artworkStats.failed_items > 0 ? 'text-warn' : 'text-fg'"
              >
                {{ formatNumber(artworkStats.failed_items) }}
              </div>
            </div>
            <div class="rounded-ui border border-border bg-bg p-3 min-w-0">
              <div class="micro-label">DISK USAGE</div>
              <div class="mt-0.5 font-mono text-base font-semibold text-fg tabular-nums">
                {{ formatBytes(artworkStats.total_bytes) }}
              </div>
            </div>
          </div>

          <div class="flex flex-wrap gap-4 pt-1">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.artwork_cache_enabled" type="checkbox" class="accent-[var(--accent)]" />
              <span>Enable Local Artwork Cache (MediaCover)</span>
            </label>
            <label
              class="inline-flex items-center gap-2 text-xs"
              :class="form.artwork_cache_enabled ? 'text-fg cursor-pointer' : 'text-muted cursor-not-allowed'"
            >
              <input
                v-model="form.artwork_cache_season_posters"
                type="checkbox"
                class="accent-[var(--accent)]"
                :disabled="!form.artwork_cache_enabled"
              />
              <span>Cache TV Season Posters</span>
            </label>
          </div>

          <label class="block max-w-xs space-y-1">
            <span class="micro-label">Soft Cache Cap (MB, 0 = Unlimited)</span>
            <input
              v-model.number="form.artwork_cache_max_mb"
              type="number"
              min="0"
              max="1048576"
              step="1"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
        </div>

        <footer class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-2">
            <button
              type="button"
              class="btn btn-sm"
              :disabled="saving || Boolean(artworkBusy)"
              @click="handleSyncArtwork"
            >
              <Loader2 v-if="artworkBusy === 'sync'" class="h-3.5 w-3.5 animate-spin" />
              <RefreshCw v-else class="h-3.5 w-3.5" />
              <span>Sync Missing</span>
            </button>
            <button
              v-if="canClearArtwork"
              type="button"
              class="btn btn-sm text-err hover:border-err/60"
              :disabled="saving || Boolean(artworkBusy)"
              @click="clearArtworkError = null; clearArtworkOpen = true"
            >
              <Loader2 v-if="artworkBusy === 'clear'" class="h-3.5 w-3.5 animate-spin" />
              <Trash2 v-else class="h-3.5 w-3.5" />
              <span>Clear &amp; Rebuild Cache</span>
            </button>
          </div>
          <button type="submit" class="btn btn-primary" :disabled="saving || Boolean(artworkBusy)">
            <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
            <Save v-else class="h-3.5 w-3.5" />
            <span>Save Artwork Settings</span>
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

    <ConfirmModal
      :open="clearArtworkOpen"
      title="Clear & Rebuild Artwork Cache?"
      message="Delete all locally cached JPEG files under media_cover/ and reset every artwork entry to pending so the background worker re-downloads them from upstream?"
      confirm-label="Clear & Rebuild"
      danger
      :busy="artworkBusy === 'clear'"
      :error="clearArtworkError"
      @close="clearArtworkOpen = false; clearArtworkError = null"
      @confirm="confirmClearArtwork"
    />
  </div>
</template>

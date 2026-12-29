<script setup lang="ts">
/**
 * Metadata & Enrichment Providers card for `/settings/metadata`.
 * Renders the Marquee Relay toggle, TheTVDB/TMDB primary provider cards, and free enrichment
 * source tiles (TVMaze, Fribb Anime Mappings, IMDb Ratings).
 */
import { computed } from 'vue';
import {
  Database,
  Film,
  FlaskConical,
  Globe,
  Loader2,
  Pencil,
  Power,
  RefreshCw,
  Sparkles,
  Star,
  Tv,
} from 'lucide-vue-next';

const props = defineProps<{
  relayAvailable: boolean;
  useMarqueeRelay: boolean;
  tvdbMode: string;
  tmdbMode: string;
  hasTvdbKey: boolean;
  hasTmdbKey: boolean;
  tvdbBaseUrl: string;
  tmdbBaseUrl: string;
  tvmazeEnabled: boolean;
  animeMappingSyncEnabled: boolean;
  imdbRatingsSyncEnabled: boolean;
  saving: boolean;
  testing: string | null;
}>();

const emit = defineEmits<{
  toggleSource: [
    field:
      | 'use_marquee_relay'
      | 'tvmaze_enabled'
      | 'anime_mapping_sync_enabled'
      | 'imdb_ratings_sync_enabled',
  ];
  openTvdb: [];
  openTmdb: [];
  test: [provider: 'tvdb' | 'tmdb' | 'tvmaze'];
  syncAnime: [];
  syncImdb: [];
}>();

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
  const tvdbActive = props.tvdbMode !== 'disabled';
  const tmdbActive = props.tmdbMode !== 'disabled';
  if (tvdbActive && tmdbActive) return 'TheTVDB + TMDB active';
  if (tvdbActive) return 'TheTVDB active · TMDB off';
  if (tmdbActive) return 'TMDB active · TheTVDB off';
  return 'Metadata API key or relay required';
});
</script>

<template>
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
                :class="useMarqueeRelay ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ useMarqueeRelay ? 'Enabled' : 'Disabled' }}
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
          @click="emit('toggleSource', 'use_marquee_relay')"
        >
          <Power class="h-3.5 w-3.5" :class="useMarqueeRelay ? 'text-ok' : 'text-muted'" />
          <span>{{ useMarqueeRelay ? 'Disable Relay' : 'Enable Relay' }}</span>
        </button>
      </div>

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
              @click="emit('test', 'tvdb')"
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
              @click="emit('openTvdb')"
            >
              <Pencil class="h-3.5 w-3.5" />
              <span>{{ hasTvdbKey || tvdbBaseUrl ? 'Configure' : 'Set API Key' }}</span>
            </button>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-x-4 gap-y-1 pt-2 border-t border-border/60 text-[11px] font-mono text-muted min-w-0">
          <span class="min-w-0 break-all">
            Endpoint:
            <strong class="text-fg font-medium break-all">
              {{
                tvdbBaseUrl
                  ? tvdbBaseUrl
                  : tvdbMode === 'relay'
                    ? 'Marquee Metadata Relay (/v4)'
                    : 'Default (api4.thetvdb.com/v4)'
              }}
            </strong>
          </span>
        </div>
      </div>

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
              @click="emit('test', 'tmdb')"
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
              @click="emit('openTmdb')"
            >
              <Pencil class="h-3.5 w-3.5" />
              <span>{{ hasTmdbKey || tmdbBaseUrl ? 'Configure' : 'Set API Key' }}</span>
            </button>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-x-4 gap-y-1 pt-2 border-t border-border/60 text-[11px] font-mono text-muted min-w-0">
          <span class="min-w-0 break-all">
            Endpoint:
            <strong class="text-fg font-medium break-all">
              {{
                tmdbBaseUrl
                  ? tmdbBaseUrl
                  : tmdbMode === 'relay'
                    ? 'Marquee Metadata Relay (/3)'
                    : 'Default (api.themoviedb.org/3)'
              }}
            </strong>
          </span>
        </div>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-3 gap-3">
        <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <Tv class="h-4 w-4 shrink-0 text-accent" />
                <span class="text-xs font-semibold text-fg truncate">TVMaze</span>
              </div>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                :class="tvmazeEnabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ tvmazeEnabled ? 'Active' : 'Disabled' }}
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
              @click="emit('toggleSource', 'tvmaze_enabled')"
            >
              <Power class="h-3.5 w-3.5" :class="tvmazeEnabled ? 'text-ok' : 'text-muted'" />
              <span>{{ tvmazeEnabled ? 'Disable' : 'Enable' }}</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="Boolean(testing)"
              @click="emit('test', 'tvmaze')"
            >
              <Loader2 v-if="testing === 'tvmaze'" class="h-3.5 w-3.5 animate-spin" />
              <FlaskConical v-else class="h-3.5 w-3.5" />
              <span>Test</span>
            </button>
          </div>
        </div>

        <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <Sparkles class="h-4 w-4 shrink-0 text-accent" />
                <span class="text-xs font-semibold text-fg truncate">Anime Mappings</span>
              </div>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                :class="animeMappingSyncEnabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ animeMappingSyncEnabled ? 'Auto-Sync' : 'Off' }}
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
              @click="emit('toggleSource', 'anime_mapping_sync_enabled')"
            >
              <Power class="h-3.5 w-3.5" :class="animeMappingSyncEnabled ? 'text-ok' : 'text-muted'" />
              <span>{{ animeMappingSyncEnabled ? 'Disable' : 'Enable' }}</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="Boolean(testing)"
              @click="emit('syncAnime')"
            >
              <Loader2 v-if="testing === 'anime'" class="h-3.5 w-3.5 animate-spin" />
              <RefreshCw v-else class="h-3.5 w-3.5" />
              <span>Sync</span>
            </button>
          </div>
        </div>

        <div class="rounded-ui border border-border bg-bg p-3.5 flex flex-col justify-between gap-3">
          <div class="space-y-1.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <Star class="h-4 w-4 shrink-0 text-accent" />
                <span class="text-xs font-semibold text-fg truncate">IMDb Ratings</span>
              </div>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip shrink-0"
                :class="imdbRatingsSyncEnabled ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
              >
                {{ imdbRatingsSyncEnabled ? 'Weekly' : 'Off' }}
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
              @click="emit('toggleSource', 'imdb_ratings_sync_enabled')"
            >
              <Power class="h-3.5 w-3.5" :class="imdbRatingsSyncEnabled ? 'text-ok' : 'text-muted'" />
              <span>{{ imdbRatingsSyncEnabled ? 'Disable' : 'Enable' }}</span>
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :disabled="Boolean(testing)"
              @click="emit('syncImdb')"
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
</template>

<script setup lang="ts">
/**
 * Data source & attribution card rendered in metadata settings and system info views.
 *
 * Displays required third-party attributions for TheTVDB, TMDB, TVmaze, IMDb, MDBList, and Trakt
 * with optional open-source license notes when `showLicense` is enabled.
 */
import { ExternalLink } from 'lucide-vue-next';

withDefaults(
  defineProps<{
    showLicense?: boolean;
  }>(),
  {
    showLicense: false,
  },
);
</script>

<template>
  <section
    class="border border-border bg-card rounded-ui overflow-hidden"
    aria-label="Data sources and attributions"
  >
    <header class="border-b border-border bg-obi px-4 py-2 flex items-center justify-between gap-2">
      <span class="micro-label">DATA SOURCES &amp; ATTRIBUTIONS</span>
      <span v-if="showLicense" class="font-mono text-[11px] text-muted">AGPL-3.0-or-later</span>
    </header>

    <div class="p-4 space-y-3 text-xs text-muted">
      <!-- TMDB (Required Logo & Disclaimer per TMDB API Terms of Use) -->
      <div class="flex flex-col sm:flex-row sm:items-center gap-2.5 pb-3 border-b border-border">
        <a
          href="https://www.themoviedb.org/"
          target="_blank"
          rel="noopener noreferrer"
          class="inline-flex items-center shrink-0 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent rounded-sm"
          aria-label="The Movie Database (TMDB)"
        >
          <svg
            xmlns="http://www.w3.org/2000/svg"
            viewBox="0 0 190 24"
            class="h-4 w-auto"
            role="img"
            aria-label="TMDB"
          >
            <defs>
              <linearGradient id="tmdb-grad" x1="0%" y1="0%" x2="100%" y2="0%">
                <stop offset="0%" stop-color="#90cea1" />
                <stop offset="56%" stop-color="#3cbec9" />
                <stop offset="100%" stop-color="#00b3e5" />
              </linearGradient>
            </defs>
            <text
              x="0"
              y="18"
              fill="url(#tmdb-grad)"
              font-family="system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif"
              font-size="18"
              font-weight="800"
              letter-spacing="1.5"
            >
              TMDB
            </text>
            <rect x="70" y="5" width="44" height="14" rx="7" fill="url(#tmdb-grad)" />
          </svg>
        </a>
        <p class="leading-relaxed">
          This product uses the
          <a
            href="https://www.themoviedb.org/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >TMDB</a>
          API but is not endorsed or certified by TMDB.
        </p>
      </div>

      <!-- TheTVDB (Required Attribution) -->
      <div class="pb-3 border-b border-border space-y-1">
        <div class="font-mono text-[11px] font-semibold text-fg">TheTVDB</div>
        <p class="leading-relaxed">
          TV series and anime metadata, episode schedules, and artwork provided by
          <a
            href="https://thetvdb.com/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg inline-flex items-center gap-0.5"
          >
            <span>TheTVDB.com</span>
            <ExternalLink class="h-2.5 w-2.5" />
          </a>
          (TheTVDB v4 API).
        </p>
      </div>

      <!-- TVMaze (Required Attribution) -->
      <div class="pb-3 border-b border-border space-y-1">
        <div class="font-mono text-[11px] font-semibold text-fg">TVMaze</div>
        <p class="leading-relaxed">
          Schedule and network metadata provided by
          <a
            href="https://www.tvmaze.com/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg inline-flex items-center gap-0.5"
          >
            <span>TVMaze</span>
            <ExternalLink class="h-2.5 w-2.5" />
          </a>
          under
          <a
            href="https://creativecommons.org/licenses/by-sa/4.0/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >CC BY-SA 4.0</a>.
        </p>
      </div>

      <!-- Community Guides & Anime Data Sources -->
      <div class="space-y-1.5">
        <div class="font-mono text-[11px] font-semibold text-fg">Community &amp; Anime Sources</div>
        <p class="leading-relaxed">
          Optional anime metadata, cross-ID mappings, and quality/naming presets credit
          <a
            href="https://anilist.co/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >AniList</a>,
          <a
            href="https://github.com/Fribb/anime-lists"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >Fribb/anime-lists</a>,
          <a
            href="https://thexem.info/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >TheXEM</a>,
          <a
            href="https://releases.moe/"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >SeaDex</a>,
          <a
            href="https://github.com/TRaSH-Guides/Guides"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >TRaSH Guides</a>, and
          <a
            href="https://github.com/Dictionarry-Hub/database"
            target="_blank"
            rel="noopener noreferrer"
            class="text-fg underline decoration-border hover:decoration-fg"
          >Dictionarry / Profilarr</a>.
        </p>
        <p v-if="showLicense" class="text-[11px] leading-relaxed pt-1">
          Marquee is free software licensed under the GNU Affero General Public License v3.0 or later
          (AGPL-3.0-or-later) and is an independent project not affiliated with or endorsed by Radarr,
          Sonarr, Servarr, Plex, Jellyfin, or Emby.
        </p>
      </div>
    </div>
  </section>
</template>

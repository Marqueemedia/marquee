<script setup lang="ts">
/**
 * Secondary metadata sidebar rail displaying IDs, technical stats, and ratings.
 */
import { computed, ref, watch } from 'vue';
import { ExternalLink } from 'lucide-vue-next';
import {
  getAnimeMappings,
  type AnimeMappingResponse,
  type ExternalIdDto,
  type MediaItemDetailResponse,
} from '@/api/media';
import type { VersionTargetDetailResponse } from '@/api/targets';
import { formatBytes, formatDate, formatDateTime } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    media: MediaItemDetailResponse;
    targets: VersionTargetDetailResponse[];
    activeTarget: VersionTargetDetailResponse | null;
    recycleBinPath?: string | null;
    readOnlyMode?: boolean;
    showStorage?: boolean;
  }>(),
  {
    recycleBinPath: null,
    readOnlyMode: false,
    showStorage: true,
  },
);

const showAllAliases = ref(false);
const animeMappings = ref<AnimeMappingResponse[]>([]);

const totalBytes = computed(() =>
  props.targets.reduce((acc, t) => acc + (t.summary.total_size_bytes || 0), 0),
);
const totalFiles = computed(() =>
  props.targets.reduce((acc, t) => acc + (t.summary.file_count || 0), 0),
);

const animeIds = computed(() =>
  props.media.external_ids.filter((e) =>
    e.provider === 'anilist' || e.provider === 'mal' || e.provider === 'anidb',
  ),
);

const showAnimeBlock = computed(
  () => props.media.media_type === 'anime' || animeIds.value.length > 0,
);

const primaryExternalIds = computed(() => {
  if (!showAnimeBlock.value) return props.media.external_ids;
  return props.media.external_ids.filter(
    (e) => e.provider !== 'anilist' && e.provider !== 'mal' && e.provider !== 'anidb',
  );
});

const visibleAliases = computed(() =>
  showAllAliases.value ? props.media.aliases : props.media.aliases.slice(0, 8),
);

const anilistIdForSeadex = computed(() => {
  const fromExt = animeIds.value.find((e) => e.provider === 'anilist')?.external_id;
  if (fromExt) return fromExt;
  const fromMap = animeMappings.value.find((m) => m.anilist_id)?.anilist_id;
  return fromMap ? String(fromMap) : null;
});

let mappingSeq = 0;
watch(
  () => [props.media.id, showAnimeBlock.value, props.media.external_ids] as const,
  async ([, isAnime, extIds]) => {
    const seq = ++mappingSeq;
    showAllAliases.value = false;
    animeMappings.value = [];
    if (!isAnime) return;
    const tmdb = extIds.find((e) => e.provider === 'tmdb_tv' || e.provider === 'tmdb_movie')?.external_id;
    const tvdb = extIds.find((e) => e.provider === 'tvdb')?.external_id;
    const anilist = extIds.find((e) => e.provider === 'anilist')?.external_id;
    const mal = extIds.find((e) => e.provider === 'mal')?.external_id;
    const anidb = extIds.find((e) => e.provider === 'anidb')?.external_id;
    const query: Record<string, number> = {};
    if (tmdb && Number.isFinite(Number(tmdb))) query.tmdb_id = Number(tmdb);
    else if (tvdb && Number.isFinite(Number(tvdb))) query.tvdb_id = Number(tvdb);
    else if (anilist && Number.isFinite(Number(anilist))) query.anilist_id = Number(anilist);
    else if (mal && Number.isFinite(Number(mal))) query.mal_id = Number(mal);
    else if (anidb && Number.isFinite(Number(anidb))) query.anidb_id = Number(anidb);
    else return;
    try {
      const res = await getAnimeMappings(query);
      if (seq !== mappingSeq) return;
      animeMappings.value = res;
    } catch {
      if (seq === mappingSeq) animeMappings.value = [];
    }
  },
  { immediate: true },
);

function externalLink(ext: ExternalIdDto): { label: string; url: string | null } {
  const encodedId = encodeURIComponent(ext.external_id);
  switch (ext.provider) {
    case 'tmdb_movie':
      return { label: `TMDB #${ext.external_id}`, url: `https://www.themoviedb.org/movie/${encodedId}` };
    case 'tmdb_tv':
      return { label: `TMDB #${ext.external_id}`, url: `https://www.themoviedb.org/tv/${encodedId}` };
    case 'imdb':
      return { label: `IMDb ${ext.external_id}`, url: `https://www.imdb.com/title/${encodedId}` };
    case 'tvdb':
      return { label: `TVDB #${ext.external_id}`, url: `https://thetvdb.com/dereferrer/series/${encodedId}` };
    case 'anilist':
      return { label: `AniList #${ext.external_id}`, url: `https://anilist.co/anime/${encodedId}` };
    case 'mal':
      return { label: `MAL #${ext.external_id}`, url: `https://myanimelist.net/anime/${encodedId}` };
    case 'anidb':
      return { label: `AniDB #${ext.external_id}`, url: `https://anidb.net/anime/${encodedId}` };
    case 'tvmaze':
      return { label: `TVMaze #${ext.external_id}`, url: `https://www.tvmaze.com/shows/${encodedId}` };
    default:
      return { label: `${ext.provider}: ${ext.external_id}`, url: null };
  }
}

function formatOrdering(ordering: string | null | undefined): string {
  switch (ordering) {
    case 'tmdb_aired':
      return 'TMDB Aired';
    case 'tmdb_episode_group':
      return 'TMDB Episode Group';
    case 'absolute':
      return 'Absolute';
    case 'tvdb_aired':
      return 'TVDB Aired';
    default:
      return ordering || '—';
  }
}

function formatMinAvailability(val: string | null | undefined): string {
  switch (val) {
    case 'announced':
      return 'Announced';
    case 'in_cinemas':
      return 'In Cinemas';
    case 'released':
      return 'Released';
    default:
      return val || '—';
  }
}
</script>

<template>
  <aside class="space-y-4 min-w-0">
    <!-- Movies: Release Windows -->
    <section
      v-if="media.media_type === 'movie'"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <header class="border-b border-border bg-obi px-3.5 py-2">
        <span class="micro-label">RELEASE WINDOWS</span>
      </header>
      <dl class="divide-y divide-border text-xs">
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">In Cinemas</dt>
          <dd class="font-mono tabular-nums text-fg">
            {{ formatDate(media.movie_details?.in_cinemas_date) }}
          </dd>
        </div>
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Digital</dt>
          <dd class="font-mono tabular-nums text-fg">
            {{ formatDate(media.movie_details?.digital_release_date) }}
          </dd>
        </div>
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Physical</dt>
          <dd class="font-mono tabular-nums text-fg">
            {{ formatDate(media.movie_details?.physical_release_date) }}
          </dd>
        </div>
        <div v-if="activeTarget" class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Min Availability</dt>
          <dd class="font-mono text-fg">
            {{ formatMinAvailability(activeTarget.summary.minimum_availability) }}
          </dd>
        </div>
      </dl>
    </section>

    <!-- TV / Anime: Series & Ordering -->
    <section
      v-if="media.media_type !== 'movie'"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <header class="border-b border-border bg-obi px-3.5 py-2">
        <span class="micro-label">SERIES &amp; ORDERING</span>
      </header>
      <dl class="divide-y divide-border text-xs">
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Series Type</dt>
          <dd class="font-mono uppercase text-fg">
            {{ media.series_details?.series_type || 'standard' }}
          </dd>
        </div>
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Episode Ordering</dt>
          <dd class="font-mono text-fg">
            {{ formatOrdering(media.series_details?.episode_ordering) }}
          </dd>
        </div>
        <div v-if="activeTarget" class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Season Folders</dt>
          <dd class="font-mono text-fg">
            {{ activeTarget.summary.use_season_folders ? 'Enabled' : 'Disabled' }}
          </dd>
        </div>
        <div
          v-if="media.series_details?.network_name"
          class="flex items-center justify-between gap-2 px-3.5 py-2"
        >
          <dt class="text-muted">Network</dt>
          <dd class="font-mono text-fg truncate">{{ media.series_details.network_name }}</dd>
        </div>
        <div
          v-if="media.series_details?.broadcast_type"
          class="flex items-center justify-between gap-2 px-3.5 py-2"
        >
          <dt class="text-muted">Broadcast</dt>
          <dd class="font-mono text-fg">{{ media.series_details.broadcast_type }}</dd>
        </div>
      </dl>
    </section>

    <!-- Anime Metadata & Aliases -->
    <section
      v-if="showAnimeBlock || media.aliases.length > 0"
      class="border border-border bg-card rounded-ui overflow-hidden"
    >
      <header class="border-b border-border bg-obi px-3.5 py-2">
        <span class="micro-label">
          {{ showAnimeBlock ? 'ANIME METADATA & ALIASES' : 'TITLE ALIASES' }}
        </span>
      </header>
      <div class="p-3.5 space-y-3 text-xs">
        <div v-if="animeIds.length > 0 || anilistIdForSeadex" class="flex flex-wrap gap-1.5">
          <a
            v-for="ext in animeIds"
            :key="`${ext.provider}-${ext.external_id}`"
            :href="externalLink(ext).url || undefined"
            target="_blank"
            rel="noopener noreferrer"
            class="inline-flex items-center gap-1 px-2 py-1 font-mono text-[11px] border border-border bg-bg text-fg hover:border-border-strong rounded-chip"
          >
            <span>{{ externalLink(ext).label }}</span>
            <ExternalLink class="h-3 w-3 text-subtle" />
          </a>
          <a
            v-if="anilistIdForSeadex"
            :href="`https://releases.moe/${encodeURIComponent(anilistIdForSeadex)}`"
            target="_blank"
            rel="noopener noreferrer"
            class="inline-flex items-center gap-1 px-2 py-1 font-mono text-[11px] border border-accent/40 bg-accent-soft text-accent hover:border-accent rounded-chip"
          >
            <span>SeaDex</span>
            <ExternalLink class="h-3 w-3" />
          </a>
        </div>

        <div v-if="animeMappings.length > 0" class="space-y-1">
          <div class="micro-label text-[10px]">ANIME MAPPINGS ({{ animeMappings.length }})</div>
          <ul class="space-y-1">
            <li
              v-for="m in animeMappings.slice(0, 6)"
              :key="String(m.id)"
              class="font-mono text-[11px] text-muted flex flex-wrap items-center gap-x-2 gap-y-0.5"
            >
              <span v-if="m.season_tmdb != null" class="text-fg">S{{ m.season_tmdb }}</span>
              <span v-if="m.anilist_id">AniList #{{ m.anilist_id }}</span>
              <span v-if="m.mal_id">MAL #{{ m.mal_id }}</span>
              <span v-if="m.anidb_id">AniDB #{{ m.anidb_id }}</span>
            </li>
          </ul>
        </div>

        <div v-if="media.aliases.length > 0" class="space-y-1">
          <div class="micro-label text-[10px]">ALIASES ({{ media.aliases.length }})</div>
          <ul class="space-y-1">
            <li
              v-for="(alias, i) in visibleAliases"
              :key="`${alias.alias}-${i}`"
              class="font-mono text-[11px] text-muted break-words"
            >
              {{ alias.alias }}
              <span v-if="alias.language" class="text-subtle">({{ alias.language }})</span>
            </li>
          </ul>
          <button
            v-if="media.aliases.length > 8"
            type="button"
            class="font-mono text-[11px] text-accent hover:underline cursor-pointer pt-0.5"
            @click="showAllAliases = !showAllAliases"
          >
            {{ showAllAliases ? 'Show fewer' : `Show all ${media.aliases.length} aliases` }}
          </button>
        </div>
      </div>
    </section>

    <!-- Storage & Footprint -->
    <section v-if="showStorage" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-3.5 py-2">
        <span class="micro-label">STORAGE &amp; FOOTPRINT</span>
      </header>
      <dl class="divide-y divide-border text-xs">
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Total Size</dt>
          <dd class="font-mono tabular-nums text-fg">{{ formatBytes(totalBytes) }}</dd>
        </div>
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Version Targets</dt>
          <dd class="font-mono tabular-nums text-fg">{{ targets.length }}</dd>
        </div>
        <div class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Owned Files</dt>
          <dd class="font-mono tabular-nums text-fg">{{ totalFiles }}</dd>
        </div>
        <div v-if="recycleBinPath" class="px-3.5 py-2 space-y-0.5">
          <dt class="text-muted">Recycle Bin</dt>
          <dd class="font-mono text-[11px] text-fg break-all">{{ recycleBinPath }}</dd>
        </div>
        <div v-if="readOnlyMode" class="flex items-center justify-between gap-2 px-3.5 py-2">
          <dt class="text-muted">Safe Mode</dt>
          <dd class="font-mono text-warn">Read-Only Active</dd>
        </div>
      </dl>
    </section>

    <!-- Identifiers & Links -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-3.5 py-2">
        <span class="micro-label">IDENTIFIERS &amp; LINKS</span>
      </header>
      <div class="p-3.5 space-y-3 text-xs">
        <div v-if="primaryExternalIds.length > 0" class="flex flex-wrap gap-1.5">
          <template v-for="ext in primaryExternalIds" :key="`${ext.provider}-${ext.external_id}`">
            <a
              v-if="externalLink(ext).url"
              :href="externalLink(ext).url!"
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-1 px-2 py-1 font-mono text-[11px] border border-border bg-bg text-fg hover:border-border-strong rounded-chip transition-colors"
            >
              <span>{{ externalLink(ext).label }}</span>
              <ExternalLink class="h-3 w-3 text-subtle" />
            </a>
            <span
              v-else
              class="px-2 py-1 font-mono text-[11px] border border-border bg-bg text-muted rounded-chip"
            >
              {{ externalLink(ext).label }}
            </span>
          </template>
        </div>
        <p v-else class="text-muted font-mono text-[11px]">No external IDs linked.</p>

        <div class="pt-2 border-t border-border flex items-center justify-between gap-2">
          <span class="text-muted">Metadata Sync</span>
          <span class="font-mono text-[11px] tabular-nums text-fg">
            {{ formatDateTime(media.last_metadata_sync_at) }}
          </span>
        </div>
      </div>
    </section>
  </aside>
</template>

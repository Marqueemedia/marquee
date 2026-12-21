<script setup lang="ts">
/**
 * Setup wizard resources & summary step (`SetupView.vue`).
 *
 * Displays configured libraries, download clients, indexers, media servers, and active
 * metadata provider status during initial onboarding.
 */
import { FlaskConical, Plus, Rocket } from 'lucide-vue-next';
import type {
  DownloadClientResponse,
  DownloadClientType,
  IndexerResponse,
} from '@/api/acquisition';
import type { MediaServerResponse, MediaServerType } from '@/api/integrations';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';

defineProps<{
  step: 'libraries' | 'downloads' | 'indexers' | 'media_servers' | 'finish';
  hasTmdbKey: boolean;
  tmdbMode?: string;
  tvdbMode?: string;
  libraries: LibraryResponse[];
  clients: DownloadClientResponse[];
  indexers: IndexerResponse[];
  mediaServers: MediaServerResponse[];
  testingIds: Set<string>;
}>();

const emit = defineEmits<{
  openLibraryPreset: [name: string, mediaType: MediaType, rootFolder: string];
  openClientPreset: [type: DownloadClientType];
  openIndexerModal: [];
  openServerPreset: [type: MediaServerType];
  testClient: [client: DownloadClientResponse];
  testIndexer: [indexer: IndexerResponse];
  testServer: [server: MediaServerResponse];
}>();
</script>

<template>
  <!-- Step 2: Libraries -->
  <div v-if="step === 'libraries'" class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Media Libraries &amp; Root Folders</h2>
      <p class="text-xs text-muted mt-0.5">Add your Movie, TV Series, or Anime libraries and point them at disk folders.</p>
    </div>

    <div class="flex flex-wrap gap-2">
      <button type="button" class="btn btn-sm" @click="emit('openLibraryPreset', 'Movies', 'movie', '/media/movies')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Movies</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openLibraryPreset', 'TV Shows', 'series', '/media/tv')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add TV Shows</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openLibraryPreset', 'Anime', 'anime', '/media/anime')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Anime</span>
      </button>
    </div>

    <div v-if="libraries.length" class="divide-y divide-border border border-border rounded-ui bg-bg">
      <div v-for="lib in libraries" :key="String(lib.id)" class="px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs">
        <div class="min-w-0">
          <span class="font-semibold text-fg">{{ lib.name }}</span>
          <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ lib.media_type }}</span>
        </div>
        <span class="font-mono text-[11px] text-muted">{{ lib.root_folders.length }} root(s)</span>
      </div>
    </div>
  </div>

  <!-- Step 3: Download Clients -->
  <div v-else-if="step === 'downloads'" class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Download Clients</h2>
      <p class="text-xs text-muted mt-0.5">Connect qBittorrent, SABnzbd, Transmission, Deluge, or NZBGet.</p>
    </div>

    <div class="flex flex-wrap gap-2">
      <button type="button" class="btn btn-sm" @click="emit('openClientPreset', 'qbittorrent')">
        <Plus class="h-3.5 w-3.5" />
        <span>qBittorrent</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openClientPreset', 'sabnzbd')">
        <Plus class="h-3.5 w-3.5" />
        <span>SABnzbd</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openClientPreset', 'transmission')">
        <Plus class="h-3.5 w-3.5" />
        <span>Transmission</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openClientPreset', 'nzbget')">
        <Plus class="h-3.5 w-3.5" />
        <span>NZBGet</span>
      </button>
    </div>

    <div v-if="clients.length" class="divide-y divide-border border border-border rounded-ui bg-bg">
      <div v-for="c in clients" :key="String(c.id)" class="px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs">
        <div class="min-w-0">
          <span class="font-semibold text-fg">{{ c.name }}</span>
          <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ c.client_type }}</span>
        </div>
        <button type="button" class="btn btn-sm" :disabled="testingIds.has(`client-${c.id}`)" @click="emit('testClient', c)">
          <FlaskConical class="h-3 w-3" />
          <span>Test</span>
        </button>
      </div>
    </div>
  </div>

  <!-- Step 4: Indexers -->
  <div v-else-if="step === 'indexers'" class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Indexers</h2>
      <p class="text-xs text-muted mt-0.5">Add Torznab, Newznab, or Prowlarr-backed indexers.</p>
    </div>

    <button type="button" class="btn btn-sm" @click="emit('openIndexerModal')">
      <Plus class="h-3.5 w-3.5" />
      <span>Add Indexer</span>
    </button>

    <div v-if="indexers.length" class="divide-y divide-border border border-border rounded-ui bg-bg">
      <div v-for="i in indexers" :key="String(i.id)" class="px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs">
        <div class="min-w-0">
          <span class="font-semibold text-fg">{{ i.name }}</span>
          <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ i.protocol }}</span>
        </div>
        <button type="button" class="btn btn-sm" :disabled="testingIds.has(`idx-${i.id}`)" @click="emit('testIndexer', i)">
          <FlaskConical class="h-3 w-3" />
          <span>Test</span>
        </button>
      </div>
    </div>
  </div>

  <!-- Step 5: Media Servers -->
  <div v-else-if="step === 'media_servers'" class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Media Servers</h2>
      <p class="text-xs text-muted mt-0.5">Notify Plex, Jellyfin, Emby, or Silo automatically on new imports.</p>
    </div>

    <div class="flex flex-wrap gap-2">
      <button type="button" class="btn btn-sm" @click="emit('openServerPreset', 'plex')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Plex</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openServerPreset', 'jellyfin')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Jellyfin</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openServerPreset', 'emby')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Emby</span>
      </button>
      <button type="button" class="btn btn-sm" @click="emit('openServerPreset', 'silo')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Silo</span>
      </button>
    </div>

    <div v-if="mediaServers.length" class="divide-y divide-border border border-border rounded-ui bg-bg">
      <div v-for="s in mediaServers" :key="String(s.id)" class="px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs">
        <div class="min-w-0">
          <span class="font-semibold text-fg">{{ s.name }}</span>
          <span class="font-mono text-[10px] uppercase text-muted ml-2">{{ s.server_type }}</span>
        </div>
        <button type="button" class="btn btn-sm" :disabled="testingIds.has(`srv-${s.id}`)" @click="emit('testServer', s)">
          <FlaskConical class="h-3 w-3" />
          <span>Test</span>
        </button>
      </div>
    </div>
  </div>

  <!-- Step 6: Finish -->
  <div v-else class="space-y-4">
    <div class="flex items-center gap-2 text-fg">
      <Rocket class="h-5 w-5 text-accent" />
      <h2 class="text-base font-semibold">You're Ready to Launch</h2>
    </div>

    <div class="grid grid-cols-2 sm:grid-cols-3 gap-2.5 font-mono text-xs">
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">TVDB (TV &amp; ANIME)</div>
        <div :class="tvdbMode && tvdbMode !== 'disabled' ? 'text-ok' : 'text-muted'">
          {{
            tvdbMode === 'api_key'
              ? 'Personal Key'
              : tvdbMode === 'custom_relay'
                ? 'Custom Relay'
                : tvdbMode === 'relay'
                  ? 'Marquee Relay'
                  : 'Skipped'
          }}
        </div>
      </div>
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">TMDB (MOVIES)</div>
        <div :class="(tmdbMode && tmdbMode !== 'disabled') || hasTmdbKey ? 'text-ok' : 'text-muted'">
          {{
            tmdbMode === 'api_key' || (!tmdbMode && hasTmdbKey)
              ? 'Personal Key'
              : tmdbMode === 'custom_relay'
                ? 'Custom Relay'
                : tmdbMode === 'relay'
                  ? 'Marquee Relay'
                  : 'Skipped'
          }}
        </div>
      </div>
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">LIBRARIES</div>
        <div class="text-fg">{{ libraries.length }} configured</div>
      </div>
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">DOWNLOAD CLIENTS</div>
        <div class="text-fg">{{ clients.length }} configured</div>
      </div>
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">INDEXERS</div>
        <div class="text-fg">{{ indexers.length }} configured</div>
      </div>
      <div class="border border-border bg-bg rounded-ui p-3">
        <div class="text-muted text-[10px]">MEDIA SERVERS</div>
        <div class="text-fg">{{ mediaServers.length }} configured</div>
      </div>
    </div>
  </div>
</template>

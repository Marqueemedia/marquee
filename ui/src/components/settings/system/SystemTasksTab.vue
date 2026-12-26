<script setup lang="ts">
/**
 * Scheduled Background Tasks tab for `SystemSettingsView`.
 *
 * Maps canonical `task_key` identifiers to human-readable labels/descriptions and emits
 * `runTask` when the operator triggers an immediate run.
 */
import { Loader2, Play } from 'lucide-vue-next';
import type { JobScheduleResponse } from '@/api/system';
import { formatDuration, formatRelative } from '@/lib/format';

defineProps<{
  schedules: JobScheduleResponse[];
  busyKey: string | null;
}>();

const emit = defineEmits<{
  runTask: [taskKey: string];
}>();

const TASK_META: Record<string, { label: string; description: string }> = {
  session_cleanup: {
    label: 'Session Cleanup',
    description: 'Prune expired user login sessions from the database.',
  },
  audit_log_pruning: {
    label: 'Audit Log Pruning',
    description: 'Trim aged security audit log entries past retention.',
  },
  housekeeping_pruning: {
    label: 'Housekeeping & Job Pruning',
    description: 'Clean up completed job history and delivered outbox events.',
  },
  config_backup: {
    label: 'Scheduled Config Backup',
    description: 'Create an automatic snapshot of Marquee settings.',
  },
  recycle_bin_cleanup: {
    label: 'Recycle Bin Cleanup',
    description: 'Delete recycled media files older than your retention window.',
  },
  completed_download_handling: {
    label: 'Completed Download Handling',
    description: 'Poll download clients, import finished releases, and clean stalled items.',
  },
  process_delayed_grabs: {
    label: 'Process Delayed Grabs',
    description: 'Evaluate releases held by Delay Profiles and grab ready candidates.',
  },
  rss_sync: {
    label: 'RSS Sync',
    description: 'Fetch latest indexer RSS feeds and grab matching wanted releases.',
  },
  missing_upgrade_sweep: {
    label: 'Missing & Upgrade Sweep',
    description: 'Search indexers for monitored missing items and quality upgrades.',
  },
  profile_sync: {
    label: 'Community Profile Sync',
    description: 'Refresh TRaSH Guides, Profilarr, and Bad Groups feeds.',
  },
  prowlarr_sync: {
    label: 'Prowlarr Sync',
    description: 'Sync indexers and download clients from Prowlarr.',
  },
  anime_mapping_sync: {
    label: 'Anime ID Mapping Sync',
    description: 'Refresh Fribb TMDB / AniList / MAL / AniDB mappings.',
  },
  imdb_ratings_sync: {
    label: 'IMDb Ratings Sync',
    description: 'Update ratings from the public non-commercial IMDb dataset.',
  },
  metadata_refresh: {
    label: 'Metadata Refresh',
    description: 'Refresh catalog titles, episode air dates, and artwork from TMDB/TVMaze.',
  },
  artwork_sync: {
    label: 'Artwork Cache Sync',
    description: 'Download, validate, and resize missing or updated local MediaCover artwork.',
  },
  library_rescan: {
    label: 'Library Disk Rescan',
    description: 'Scan configured root folders for new, moved, or removed files.',
  },
  collection_sync: {
    label: 'Collection Sync',
    description: 'Refresh TMDB movie collections and monitored sequels.',
  },
  plex_watchlist_sync: {
    label: 'Plex Watchlist Sync',
    description: 'Sync Plex Discover Watchlists for linked users and process auto-requests.',
  },
  mdblist_watchlist_sync: {
    label: 'MDBList Watchlist Sync',
    description: 'Sync linked MDBList Watchlists and process user auto-requests.',
  },
  trakt_watchlist_sync: {
    label: 'Trakt Watchlist Sync',
    description: 'Sync linked Trakt Watchlists (with OAuth token refresh) and process auto-requests.',
  },
  import_list_sync_all: {
    label: 'Import Lists Sweep',
    description: 'Sync due MDBList, Trakt, TMDB, Plex, Letterboxd, Custom JSON, and Custom RSS import lists into Discover shelves, libraries, or requests.',
  },
};

function taskLabel(taskKey: string): string {
  return TASK_META[taskKey]?.label ?? taskKey;
}

function taskDescription(taskKey: string): string | null {
  return TASK_META[taskKey]?.description ?? null;
}
</script>

<template>
  <section class="divide-y divide-border border border-border rounded-ui bg-card">
    <div
      v-for="task in schedules"
      :key="task.task_key"
      class="p-3.5 flex items-center justify-between gap-2 text-xs min-w-0"
    >
      <div class="min-w-0 space-y-0.5">
        <div class="flex flex-wrap items-center gap-2">
          <span class="font-semibold text-fg truncate">{{ taskLabel(task.task_key) }}</span>
          <span
            v-if="taskLabel(task.task_key) !== task.task_key"
            class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
          >
            {{ task.task_key }}
          </span>
        </div>
        <p v-if="taskDescription(task.task_key)" class="text-xs text-muted">
          {{ taskDescription(task.task_key) }}
        </p>
        <div class="font-mono text-[11px] text-muted tabular-nums">
          Every {{ formatDuration(task.interval_secs) }}
          <template v-if="task.last_run_at"> · Last {{ formatRelative(task.last_run_at) }}</template>
          <template v-if="task.last_status"> ({{ task.last_status }})</template>
        </div>
      </div>
      <button
        type="button"
        class="btn btn-sm shrink-0"
        :disabled="busyKey === task.task_key"
        @click="emit('runTask', task.task_key)"
      >
        <Loader2 v-if="busyKey === task.task_key" class="h-3.5 w-3.5 animate-spin" />
        <Play v-else class="h-3.5 w-3.5" />
        <span>Run Now</span>
      </button>
    </div>
  </section>
</template>

<script setup lang="ts">
/**
 * Download Handling tab for `DownloadsSettingsView`.
 *
 * Houses completed download handling (CDH), seeding limits, stalled/slow torrent cleanup,
 * and the post-import `CrossSeedCard` webhook configuration.
 */
import { Loader2, Save } from 'lucide-vue-next';
import CrossSeedCard from './CrossSeedCard.vue';
import type { AutomationSettingsDto } from '@/api/settings';

export interface DownloadHandlingForm {
  cdh_interval_seconds: number;
  max_concurrent_downloads: number;
  default_seed_ratio_limit: number | null;
  default_seed_time_limit_mins: number | null;
  reap_dead_tracker_seeds: boolean;
  dead_tracker_grace_mins: number;
  auto_blocklist_on_failure: boolean;
  stalled_cleanup_enabled: boolean;
  max_stalled_mins: number;
  max_metadata_mins: number;
  min_download_speed_kbps: number;
  max_download_eta_hours: number;
  stalled_max_progress_pct: number;
}

defineProps<{
  handling: DownloadHandlingForm;
  savingHandling: boolean;
  automation: AutomationSettingsDto | null;
}>();

const emit = defineEmits<{
  saveHandling: [];
  'update:automation': [value: AutomationSettingsDto];
  feedback: [message: string];
  error: [message: string];
}>();
</script>

<template>
  <div class="space-y-4">
    <form
      class="border border-border bg-card rounded-ui overflow-hidden"
      @submit.prevent="emit('saveHandling')"
    >
      <header class="border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">COMPLETED DOWNLOAD HANDLING, SEEDING &amp; STALLED CLEANUP</span>
      </header>
      <div class="p-4 space-y-4">
        <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">CDH Poll Interval (sec)</span>
            <input v-model.number="handling.cdh_interval_seconds" type="number" min="15" max="3600" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Max Concurrent DLs (0 = unlimited)</span>
            <input v-model.number="handling.max_concurrent_downloads" type="number" min="0" max="100" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Default Seed Ratio</span>
            <input
              v-model.number="handling.default_seed_ratio_limit"
              type="number"
              step="0.1"
              min="0"
              class="field font-mono text-base sm:text-sm"
              placeholder="Client default"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Default Seed Time (min)</span>
            <input
              v-model.number="handling.default_seed_time_limit_mins"
              type="number"
              min="0"
              class="field font-mono text-base sm:text-sm"
              placeholder="Client default"
            />
          </label>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-6 gap-3">
          <label class="block space-y-1">
            <span class="micro-label">Max Stalled Time (min)</span>
            <input v-model.number="handling.max_stalled_mins" type="number" min="1" max="43200" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Max Metadata Wait (min)</span>
            <input v-model.number="handling.max_metadata_mins" type="number" min="1" max="10080" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Min Speed Floor (KB/s)</span>
            <input v-model.number="handling.min_download_speed_kbps" type="number" min="0" max="1000000" class="field font-mono text-base sm:text-sm" placeholder="0 = off" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Max ETA Ceiling (hrs)</span>
            <input v-model.number="handling.max_download_eta_hours" type="number" min="0" max="720" class="field font-mono text-base sm:text-sm" placeholder="0 = off" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">H&amp;R Progress Guard (%)</span>
            <input v-model.number="handling.stalled_max_progress_pct" type="number" min="0" max="100" class="field font-mono text-base sm:text-sm" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Dead-Tracker Grace (min)</span>
            <input v-model.number="handling.dead_tracker_grace_mins" type="number" min="0" max="1440" class="field font-mono text-base sm:text-sm" placeholder="0 = off" />
          </label>
        </div>
        <p class="text-[11px] text-muted">
          Stalled &amp; slow eviction skips downloads at or above the H&amp;R Progress Guard (100% disables the cap) and requires sustained speed recovery before resetting timers. Fatal tracker errors (unregistered/deleted/banned/trumped) fail fast automatically and reap ImportedSeeding torrents after the grace period (0 disables reaping; min 5m when enabled) while preserving shared cross-seed payloads.
        </p>

        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5 pt-2 border-t border-border">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="handling.auto_blocklist_on_failure" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto-blocklist failed downloads</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="handling.stalled_cleanup_enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto-remove stalled &amp; metadata-stuck torrents</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="handling.reap_dead_tracker_seeds" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto-reap unregistered &amp; trumped seeding torrents</span>
          </label>
        </div>
      </div>
      <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
        <button type="submit" class="btn btn-primary" :disabled="savingHandling">
          <Loader2 v-if="savingHandling" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Download Handling</span>
        </button>
      </footer>
    </form>

    <CrossSeedCard
      :automation="automation"
      @update:automation="emit('update:automation', $event)"
      @feedback="emit('feedback', $event)"
      @error="emit('error', $event)"
    />
  </div>
</template>

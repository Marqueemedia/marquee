<script setup lang="ts">
/**
 * Settings tab for automation policies including propers/repacks handling, pre-air guard, SeaDex bonuses, and search/grab limits.
 */
import { Loader2, Save } from 'lucide-vue-next';

export interface SearchAutoForm {
  rss_sync_interval_minutes: number;
  missing_upgrade_sweep_interval_minutes: number;
  sweep_batch_size: number;
  sweep_cooldown_hours: number;
  max_auto_grabs_per_hour: number;
  propers_repacks_policy: 'prefer_and_upgrade' | 'do_not_upgrade' | 'do_not_prefer';
  auto_search_on_add: boolean;
  broadcast_pre_air_guard_enabled: boolean;
  sequel_warmup_enabled: boolean;
}

defineProps<{
  form: SearchAutoForm;
  saving: boolean;
  disabled?: boolean;
  loadError?: string;
}>();

const emit = defineEmits<{
  save: [];
}>();
</script>

<template>
  <form
    class="border border-border bg-card rounded-ui overflow-hidden"
    @submit.prevent="emit('save')"
  >
    <header class="border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">RSS SYNC, SWEEP CADENCE &amp; SEARCH RULES</span>
    </header>
    <div class="p-4 space-y-4">
      <p v-if="loadError" class="alert alert-err text-xs" role="alert">{{ loadError }}</p>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">RSS Sync Interval (min)</span>
          <input v-model.number="form.rss_sync_interval_minutes" type="number" min="5" max="1440" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Missing / Upgrade Sweep (min)</span>
          <input v-model.number="form.missing_upgrade_sweep_interval_minutes" type="number" min="15" max="10080" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Sweep Batch Size</span>
          <input v-model.number="form.sweep_batch_size" type="number" min="1" max="500" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Sweep Cooldown (hrs, 0 = off)</span>
          <input v-model.number="form.sweep_cooldown_hours" type="number" min="0" max="720" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Max Auto-Grabs / Hr (0 = unlimited)</span>
          <input v-model.number="form.max_auto_grabs_per_hour" type="number" min="0" max="1000" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>

      <label class="block max-w-sm space-y-1">
        <span class="micro-label">Propers &amp; Repacks</span>
        <select v-model="form.propers_repacks_policy" class="field text-base sm:text-sm">
          <option value="prefer_and_upgrade">Prefer and Upgrade</option>
          <option value="do_not_upgrade">Do Not Upgrade Automatically</option>
          <option value="do_not_prefer">Do Not Prefer (Use Custom Formats)</option>
        </select>
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 pt-2 border-t border-border">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.auto_search_on_add" type="checkbox" class="accent-[var(--accent)]" />
          <span>Automatically search when adding new titles</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.broadcast_pre_air_guard_enabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>Guard against pre-air fake releases</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="form.sequel_warmup_enabled" data-sequel-warmup-checkbox type="checkbox" class="accent-[var(--accent)]" />
          <span>Auto-queue next franchise sequel or season when finished</span>
        </label>
      </div>
    </div>
    <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
      <button type="submit" class="btn btn-primary" :disabled="saving || disabled">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Search Automation</span>
      </button>
    </footer>
  </form>
</template>

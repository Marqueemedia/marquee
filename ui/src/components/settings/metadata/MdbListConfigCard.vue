<script setup lang="ts">
/**
 * MDBList metadata, ratings sync, and import list configuration card (`MetadataSettingsView.vue`).
 *
 * Uses explicit `defineModel` bindings for MDBList fields and emits save/test/sync/clear actions
 * so `MetadataSettingsView.vue` stays focused on layout orchestration.
 */
import { FlaskConical, Loader2, RefreshCw, Save } from 'lucide-vue-next';

const apiKey = defineModel<string>('apiKey', { required: true });
const dailyBudget = defineModel<number>('dailyBudget', { required: true });
const ratingsSyncEnabled = defineModel<boolean>('ratingsSyncEnabled', { required: true });
const ratingsTtlDays = defineModel<number>('ratingsTtlDays', { required: true });

defineProps<{
  hasKey: boolean;
  saving: boolean;
  testing: string | null;
}>();

const emit = defineEmits<{
  test: [];
  syncRatings: [];
  requestClearKey: [];
  save: [];
}>();
</script>

<template>
  <div class="rounded-ui border border-border bg-bg p-4 space-y-3">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0 flex-1 space-y-0.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-sm font-semibold text-fg">MDBList</span>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
            :class="hasKey ? 'bg-ok-soft text-ok' : 'bg-obi text-muted'"
          >
            {{ hasKey ? 'Configured' : 'Optional' }}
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
          :disabled="Boolean(testing) || (!hasKey && !apiKey.trim())"
          @click="emit('test')"
        >
          <Loader2 v-if="testing === 'mdblist'" class="h-3.5 w-3.5 animate-spin" />
          <FlaskConical v-else class="h-3.5 w-3.5" />
          <span>Test</span>
        </button>
        <button
          v-if="hasKey"
          type="button"
          class="btn btn-sm"
          :disabled="Boolean(testing)"
          @click="emit('syncRatings')"
        >
          <Loader2 v-if="testing === 'mdblist_ratings'" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Sync Ratings</span>
        </button>
        <button
          v-if="hasKey"
          type="button"
          class="btn btn-sm text-err"
          :disabled="saving"
          @click="emit('requestClearKey')"
        >
          <span>Clear Key</span>
        </button>
      </div>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3 pt-1">
      <label class="block space-y-1 sm:col-span-2">
        <span class="micro-label">MDBList API Key</span>
        <input
          v-model="apiKey"
          type="password"
          autocomplete="new-password"
          class="field text-base sm:text-sm font-mono"
          :placeholder="hasKey ? '•••••••• (saved — leave blank to keep)' : 'Paste key from mdblist.com/preferences'"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Daily Ratings Budget</span>
        <input
          v-model.number="dailyBudget"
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
            v-model="ratingsSyncEnabled"
            type="checkbox"
            class="accent-[var(--accent)]"
          />
          <span>Enable Daily Aggregated Ratings Sync</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-muted">
          <span>Cache TTL (days):</span>
          <input
            v-model.number="ratingsTtlDays"
            type="number"
            min="1"
            max="90"
            class="field w-20 text-base sm:text-sm font-mono py-1"
          />
        </label>
      </div>
      <button type="button" class="btn btn-primary btn-sm" :disabled="saving" @click="emit('save')">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save MDBList</span>
      </button>
    </div>
  </div>
</template>

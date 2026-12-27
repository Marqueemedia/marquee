<script setup lang="ts">
/**
 * Catalog Preferences form card for `/settings/metadata`.
 * Edits global metadata language, region, default episode ordering, English title preference,
 * and adult search inclusion.
 */
import { Loader2, Save } from 'lucide-vue-next';
import {
  METADATA_LANGUAGE_OPTIONS as LANGUAGE_OPTIONS,
  METADATA_REGION_OPTIONS as REGION_OPTIONS,
} from '@/lib/metadataOptions';

const language = defineModel<string>('language', { required: true });
const region = defineModel<string>('region', { required: true });
const defaultEpisodeOrdering = defineModel<string>('defaultEpisodeOrdering', { required: true });
const preferEnglishTitles = defineModel<boolean>('preferEnglishTitles', { required: true });
const includeAdult = defineModel<boolean>('includeAdult', { required: true });

defineProps<{
  saving: boolean;
}>();

const emit = defineEmits<{
  save: [];
}>();
</script>

<template>
  <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="emit('save')">
    <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <span class="micro-label">CATALOG PREFERENCES</span>
    </header>

    <div class="p-4 space-y-4">
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Metadata Language</span>
          <select v-model="language" class="field text-base sm:text-sm">
            <option v-for="opt in LANGUAGE_OPTIONS" :key="opt.value" :value="opt.value">
              {{ opt.label }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Region</span>
          <select v-model="region" class="field text-base sm:text-sm">
            <option v-for="opt in REGION_OPTIONS" :key="opt.value" :value="opt.value">
              {{ opt.label }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Default Episode Ordering</span>
          <select v-model="defaultEpisodeOrdering" class="field text-base sm:text-sm">
            <option value="tvdb_aired">TVDB Aired</option>
            <option value="tmdb_aired">TMDB Aired</option>
            <option value="tmdb_episode_group">TMDB Episode Group</option>
            <option value="absolute">Absolute</option>
          </select>
        </label>
      </div>

      <div class="flex flex-wrap gap-4 pt-1">
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="preferEnglishTitles" type="checkbox" class="accent-[var(--accent)]" />
          <span>Prefer English Titles</span>
        </label>
        <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
          <input v-model="includeAdult" type="checkbox" class="accent-[var(--accent)]" />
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

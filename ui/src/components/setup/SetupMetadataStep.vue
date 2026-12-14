<script setup lang="ts">
import { ref } from 'vue';
import { Eye, EyeOff, FlaskConical } from 'lucide-vue-next';
import type { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';

const METADATA_LANGUAGES = [
  { value: 'en-US', label: 'English (US)' },
  { value: 'en-GB', label: 'English (UK)' },
  { value: 'de-DE', label: 'German (de-DE)' },
  { value: 'fr-FR', label: 'French (fr-FR)' },
  { value: 'es-ES', label: 'Spanish (es-ES)' },
  { value: 'it-IT', label: 'Italian (it-IT)' },
  { value: 'pt-BR', label: 'Portuguese (pt-BR)' },
  { value: 'nl-NL', label: 'Dutch (nl-NL)' },
  { value: 'ja-JP', label: 'Japanese (ja-JP)' },
  { value: 'ko-KR', label: 'Korean (ko-KR)' },
  { value: 'zh-CN', label: 'Chinese (zh-CN)' },
];

const METADATA_REGIONS = [
  { value: 'US', label: 'United States (US)' },
  { value: 'GB', label: 'United Kingdom (GB)' },
  { value: 'CA', label: 'Canada (CA)' },
  { value: 'AU', label: 'Australia (AU)' },
  { value: 'DE', label: 'Germany (DE)' },
  { value: 'FR', label: 'France (FR)' },
  { value: 'ES', label: 'Spain (ES)' },
  { value: 'JP', label: 'Japan (JP)' },
];

defineProps<{
  metadata: ReturnType<typeof useMetadataSettingsForm>;
}>();

const showMetadataKeys = ref(false);
</script>

<template>
  <div class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Metadata Providers (TMDB / TVDB)</h2>
      <p class="text-xs text-muted mt-0.5">
        Required for poster artwork, search lookup, collections, and episode calendars.
      </p>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <div class="space-y-1">
        <label for="setup-tmdb-key" class="micro-label block">
          TMDB API Key
          <span v-if="metadata.hasTmdbKey.value" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="setup-tmdb-key"
            v-model="metadata.form.tmdb_api_key"
            :type="showMetadataKeys ? 'text' : 'password'"
            class="field pr-10 font-mono text-base sm:text-sm"
            :placeholder="metadata.hasTmdbKey.value ? '•••••••• (saved)' : 'Enter TMDB v3 key or v4 token'"
            autocomplete="off"
          />
          <button
            type="button"
            aria-label="Toggle metadata API key visibility"
            :aria-pressed="showMetadataKeys"
            class="absolute right-1.5 top-1/2 -translate-y-1/2 flex h-8 w-8 items-center justify-center text-muted hover:text-fg cursor-pointer"
            @click="showMetadataKeys = !showMetadataKeys"
          >
            <EyeOff v-if="showMetadataKeys" class="h-4 w-4" />
            <Eye v-else class="h-4 w-4" />
          </button>
        </div>
      </div>
      <div class="space-y-1">
        <label for="setup-tvdb-key" class="micro-label block">
          TVDB API Key (optional)
          <span v-if="metadata.hasTvdbKey.value" class="text-ok ml-1">(Configured)</span>
        </label>
        <input
          id="setup-tvdb-key"
          v-model="metadata.form.tvdb_api_key"
          :type="showMetadataKeys ? 'text' : 'password'"
          class="field font-mono text-base sm:text-sm"
          :placeholder="metadata.hasTvdbKey.value ? '•••••••• (saved)' : 'Optional'"
          autocomplete="off"
        />
      </div>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">Language</span>
        <select v-model="metadata.form.language" class="field text-base sm:text-sm">
          <option v-for="opt in METADATA_LANGUAGES" :key="opt.value" :value="opt.value">
            {{ opt.label }}
          </option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Region</span>
        <select v-model="metadata.form.region" class="field text-base sm:text-sm">
          <option v-for="opt in METADATA_REGIONS" :key="opt.value" :value="opt.value">
            {{ opt.label }}
          </option>
        </select>
      </label>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn btn-sm"
        :disabled="Boolean(metadata.testing.value)"
        @click="metadata.runTest('tmdb')"
      >
        <FlaskConical class="h-3.5 w-3.5" />
        <span>Test TMDB</span>
      </button>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="Boolean(metadata.testing.value)"
        @click="metadata.runTest('tvdb')"
      >
        <FlaskConical class="h-3.5 w-3.5" />
        <span>Test TVDB</span>
      </button>
    </div>
  </div>
</template>

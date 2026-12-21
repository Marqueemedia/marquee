<script setup lang="ts">
/**
 * Setup wizard metadata step (`SetupView.vue`).
 *
 * Displays the zero-key Marquee Metadata Relay ready state when available, exposes connectivity
 * tests for both TheTVDB and TMDB, and offers an optional collapsible section for personal API keys.
 */
import { computed, ref } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
} from 'lucide-vue-next';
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

const props = defineProps<{
  metadata: ReturnType<typeof useMetadataSettingsForm>;
}>();

const showMetadataKeys = ref(false);
const showPersonalKeys = ref(false);

const relayActive = computed(
  () => props.metadata.relayAvailable.value && props.metadata.form.use_marquee_relay,
);
</script>

<template>
  <div class="space-y-4">
    <div>
      <h2 class="text-base font-semibold text-fg">Metadata Providers (TheTVDB &amp; TMDB)</h2>
      <p class="text-xs text-muted mt-0.5">
        TheTVDB powers TV Series &amp; Anime metadata and episode calendars; TMDB powers Movies, Discover, Collections, and cast &amp; crew.
      </p>
    </div>

    <div
      v-if="relayActive"
      class="flex items-start gap-2.5 rounded-ui border border-ok/40 bg-ok-soft px-3.5 py-2.5 text-xs text-ok"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0 mt-0.5" />
      <div class="space-y-0.5">
        <div class="font-semibold">Built-in Marquee Metadata Relay: Active</div>
        <p class="text-[11px] opacity-90">
          Works out of the box with zero API keys required (TheTVDB for TV &amp; Anime, TMDB for Movies). You can optionally add personal API keys below at any time.
        </p>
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

    <!-- Collapsible Personal API Keys when Relay is active, expanded otherwise -->
    <div v-if="relayActive" class="border border-border rounded-ui bg-bg">
      <button
        type="button"
        class="w-full px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-muted hover:text-fg cursor-pointer"
        :aria-expanded="showPersonalKeys"
        @click="showPersonalKeys = !showPersonalKeys"
      >
        <span class="inline-flex items-center gap-1.5">
          <ChevronDown v-if="showPersonalKeys" class="h-3.5 w-3.5" />
          <ChevronRight v-else class="h-3.5 w-3.5" />
          <span>USE PERSONAL API KEYS (OPTIONAL)</span>
        </span>
        <span>
          {{
            metadata.hasTvdbKey.value || metadata.hasTvdbPin.value || metadata.hasTmdbKey.value
              ? 'Custom key configured'
              : 'Using relay'
          }}
        </span>
      </button>

      <div v-if="showPersonalKeys" class="px-3 pb-3 pt-2.5 border-t border-border space-y-3">
        <div class="space-y-1 max-w-md">
          <label for="setup-tvdb-key" class="micro-label block">
            TheTVDB v4 API Key (optional)
            <span v-if="metadata.hasTvdbKey.value" class="text-ok ml-1">(Configured)</span>
          </label>
          <div class="relative">
            <input
              id="setup-tvdb-key"
              v-model="metadata.form.tvdb_api_key"
              :type="showMetadataKeys ? 'text' : 'password'"
              class="field pr-10 font-mono text-base sm:text-sm"
              :placeholder="metadata.hasTvdbKey.value ? '•••••••• (saved)' : 'Enter TheTVDB v4 API key'"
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

        <div class="space-y-1 max-w-md">
          <label for="setup-tvdb-pin" class="micro-label block">
            TheTVDB Subscriber PIN (optional)
            <span v-if="metadata.hasTvdbPin.value" class="text-ok ml-1">(Configured)</span>
          </label>
          <input
            id="setup-tvdb-pin"
            v-model="metadata.form.tvdb_pin"
            :type="showMetadataKeys ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm"
            :placeholder="metadata.hasTvdbPin.value ? '•••••••• (saved)' : 'Only needed for user-supported TVDB keys'"
            autocomplete="off"
          />
        </div>

        <div class="space-y-1 max-w-md">
          <label for="setup-tmdb-key" class="micro-label block">
            TMDB API Key (optional)
            <span v-if="metadata.hasTmdbKey.value" class="text-ok ml-1">(Configured)</span>
          </label>
          <input
            id="setup-tmdb-key"
            v-model="metadata.form.tmdb_api_key"
            :type="showMetadataKeys ? 'text' : 'password'"
            class="field font-mono text-base sm:text-sm"
            :placeholder="metadata.hasTmdbKey.value ? '•••••••• (saved)' : 'Enter TMDB v3 key or v4 token'"
            autocomplete="off"
          />
        </div>
      </div>
    </div>

    <div v-else class="space-y-3">
      <div class="space-y-1 max-w-md">
        <label for="setup-tvdb-key" class="micro-label block">
          TheTVDB v4 API Key (TV Series &amp; Anime)
          <span v-if="metadata.hasTvdbKey.value" class="text-ok ml-1">(Configured)</span>
        </label>
        <div class="relative">
          <input
            id="setup-tvdb-key"
            v-model="metadata.form.tvdb_api_key"
            :type="showMetadataKeys ? 'text' : 'password'"
            class="field pr-10 font-mono text-base sm:text-sm"
            :placeholder="metadata.hasTvdbKey.value ? '•••••••• (saved)' : 'Enter TheTVDB v4 API key'"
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

      <div class="space-y-1 max-w-md">
        <label for="setup-tvdb-pin" class="micro-label block">
          TheTVDB Subscriber PIN (optional)
          <span v-if="metadata.hasTvdbPin.value" class="text-ok ml-1">(Configured)</span>
        </label>
        <input
          id="setup-tvdb-pin"
          v-model="metadata.form.tvdb_pin"
          :type="showMetadataKeys ? 'text' : 'password'"
          class="field font-mono text-base sm:text-sm"
          :placeholder="metadata.hasTvdbPin.value ? '•••••••• (saved)' : 'Only needed for user-supported TVDB keys'"
          autocomplete="off"
        />
      </div>

      <div class="space-y-1 max-w-md">
        <label for="setup-tmdb-key" class="micro-label block">
          TMDB API Key (Movies &amp; Discover)
          <span v-if="metadata.hasTmdbKey.value" class="text-ok ml-1">(Configured)</span>
        </label>
        <input
          id="setup-tmdb-key"
          v-model="metadata.form.tmdb_api_key"
          :type="showMetadataKeys ? 'text' : 'password'"
          class="field font-mono text-base sm:text-sm"
          :placeholder="metadata.hasTmdbKey.value ? '•••••••• (saved)' : 'Enter TMDB v3 key or v4 token'"
          autocomplete="off"
        />
      </div>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn btn-sm"
        :disabled="Boolean(metadata.testing.value)"
        @click="metadata.runTest('tvdb')"
      >
        <Loader2 v-if="metadata.testing.value === 'tvdb'" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test TVDB</span>
      </button>
      <button
        type="button"
        class="btn btn-sm"
        :disabled="Boolean(metadata.testing.value)"
        @click="metadata.runTest('tmdb')"
      >
        <Loader2 v-if="metadata.testing.value === 'tmdb'" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test TMDB</span>
      </button>
    </div>
  </div>
</template>

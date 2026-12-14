<script setup lang="ts">
import { onMounted, ref } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  FlaskConical,
  Loader2,
  RefreshCw,
  Save,
  Trash2,
} from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DataAttributionsCard from '@/components/common/DataAttributionsCard.vue';
import { useMetadataSettingsForm } from '@/composables/useMetadataSettingsForm';

const LANGUAGE_OPTIONS = [
  { value: 'en-US', label: 'English (US)' },
  { value: 'en-GB', label: 'English (UK)' },
  { value: 'de-DE', label: 'German (de-DE)' },
  { value: 'fr-FR', label: 'French (fr-FR)' },
  { value: 'es-ES', label: 'Spanish (es-ES)' },
  { value: 'es-MX', label: 'Spanish (es-MX)' },
  { value: 'it-IT', label: 'Italian (it-IT)' },
  { value: 'pt-BR', label: 'Portuguese (pt-BR)' },
  { value: 'nl-NL', label: 'Dutch (nl-NL)' },
  { value: 'ja-JP', label: 'Japanese (ja-JP)' },
  { value: 'ko-KR', label: 'Korean (ko-KR)' },
  { value: 'zh-CN', label: 'Chinese (zh-CN)' },
];

const REGION_OPTIONS = [
  { value: 'US', label: 'United States (US)' },
  { value: 'GB', label: 'United Kingdom (GB)' },
  { value: 'CA', label: 'Canada (CA)' },
  { value: 'AU', label: 'Australia (AU)' },
  { value: 'DE', label: 'Germany (DE)' },
  { value: 'FR', label: 'France (FR)' },
  { value: 'ES', label: 'Spain (ES)' },
  { value: 'IT', label: 'Italy (IT)' },
  { value: 'NL', label: 'Netherlands (NL)' },
  { value: 'JP', label: 'Japan (JP)' },
  { value: 'KR', label: 'South Korea (KR)' },
  { value: 'BR', label: 'Brazil (BR)' },
];

const showSecrets = ref(false);
const showAdvanced = ref(false);
const pendingClearSecret = ref<'tmdb' | 'tvdb' | 'tvdb_pin' | null>(null);
const clearSecretError = ref<string | null>(null);

const SECRET_LABELS: Record<'tmdb' | 'tvdb' | 'tvdb_pin', string> = {
  tmdb: 'TMDB API Key / Read Token',
  tvdb: 'TVDB API Key',
  tvdb_pin: 'TVDB Subscriber PIN',
};

function requestClearSecret(kind: 'tmdb' | 'tvdb' | 'tvdb_pin'): void {
  clearSecretError.value = null;
  pendingClearSecret.value = kind;
}

function closeClearSecretModal(): void {
  pendingClearSecret.value = null;
  clearSecretError.value = null;
}

async function confirmClearSecret(): Promise<void> {
  if (!pendingClearSecret.value) return;
  clearSecretError.value = null;
  const kind = pendingClearSecret.value;
  const ok = await clearSecret(kind);
  if (ok) {
    closeClearSecretModal();
  } else {
    clearSecretError.value = error.value || 'Failed to clear stored credential.';
  }
}

const {
  loading,
  saving,
  testing,
  error,
  feedback,
  hasTmdbKey,
  hasTvdbKey,
  hasTvdbPin,
  form,
  load,
  save,
  clearSecret,
  runTest,
  handleSyncAnime,
} = useMetadataSettingsForm();

onMounted(() => void load());
</script>

<template>
  <div class="space-y-4 max-w-4xl min-w-0">
    <p class="text-sm text-muted">
      Configure TMDB, TVDB, TVMaze, and Anime ID mapping providers. API keys are encrypted at rest and never returned in plaintext.
    </p>

    <div
      v-if="feedback"
      class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2 rounded-ui text-xs font-mono"
      role="status"
    >
      <CheckCircle2 class="h-4 w-4 shrink-0" />
      <span>{{ feedback }}</span>
    </div>
    <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

    <div v-if="loading" class="py-12 text-center text-xs font-mono text-muted">Loading metadata settings…</div>

    <form v-else class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="save()">
      <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">METADATA PROVIDERS &amp; CREDENTIALS</span>
        <button
          type="button"
          class="btn btn-sm"
          @click="showSecrets = !showSecrets"
        >
          <EyeOff v-if="showSecrets" class="h-3.5 w-3.5" />
          <Eye v-else class="h-3.5 w-3.5" />
          <span>{{ showSecrets ? 'Hide Keys' : 'Show Keys' }}</span>
        </button>
      </header>

      <div class="p-4 space-y-4">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <div class="space-y-1">
            <div class="flex items-center justify-between gap-2">
              <span class="micro-label">
                TMDB API Key / Read Token
                <span v-if="hasTmdbKey" class="text-ok ml-1">(Configured)</span>
              </span>
              <button
                v-if="hasTmdbKey"
                type="button"
                class="text-[11px] font-mono text-err hover:underline inline-flex items-center gap-1"
                :disabled="saving"
                @click="requestClearSecret('tmdb')"
              >
                <Trash2 class="h-3 w-3" />
                <span>Clear</span>
              </button>
            </div>
            <input
              v-model="form.tmdb_api_key"
              :type="showSecrets ? 'text' : 'password'"
              class="field font-mono text-base sm:text-sm"
              :placeholder="hasTmdbKey ? '•••••••• (leave blank to keep)' : 'Enter TMDB v3 key or v4 token'"
              autocomplete="off"
            />
          </div>

          <div class="space-y-1">
            <div class="flex items-center justify-between gap-2">
              <span class="micro-label">
                TVDB API Key (optional)
                <span v-if="hasTvdbKey" class="text-ok ml-1">(Configured)</span>
              </span>
              <button
                v-if="hasTvdbKey"
                type="button"
                class="text-[11px] font-mono text-err hover:underline inline-flex items-center gap-1"
                :disabled="saving"
                @click="requestClearSecret('tvdb')"
              >
                <Trash2 class="h-3 w-3" />
                <span>Clear</span>
              </button>
            </div>
            <input
              v-model="form.tvdb_api_key"
              :type="showSecrets ? 'text' : 'password'"
              class="field font-mono text-base sm:text-sm"
              :placeholder="hasTvdbKey ? '•••••••• (leave blank to keep)' : 'Enter TVDB v4 key'"
              autocomplete="off"
            />
          </div>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <div class="space-y-1">
            <div class="flex items-center justify-between gap-2">
              <span class="micro-label">
                TVDB Subscriber PIN
                <span v-if="hasTvdbPin" class="text-ok ml-1">(Set)</span>
              </span>
              <button
                v-if="hasTvdbPin"
                type="button"
                class="text-[11px] font-mono text-err hover:underline"
                :disabled="saving"
                @click="requestClearSecret('tvdb_pin')"
              >
                Clear
              </button>
            </div>
            <input
              v-model="form.tvdb_pin"
              :type="showSecrets ? 'text' : 'password'"
              class="field font-mono text-base sm:text-sm"
              :placeholder="hasTvdbPin ? '••••••••' : 'Optional'"
              autocomplete="off"
            />
          </div>
          <label class="block space-y-1">
            <span class="micro-label">Metadata Language</span>
            <select v-model="form.language" class="field text-base sm:text-sm">
              <option v-for="opt in LANGUAGE_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Region</span>
            <select v-model="form.region" class="field text-base sm:text-sm">
              <option v-for="opt in REGION_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </label>
        </div>

        <label class="block space-y-1 max-w-xs">
          <span class="micro-label">Default Episode Ordering</span>
          <select v-model="form.default_episode_ordering" class="field text-base sm:text-sm">
            <option value="tmdb_aired">TMDB Aired</option>
            <option value="tmdb_episode_group">TMDB Episode Group</option>
            <option value="absolute">Absolute</option>
            <option value="tvdb_aired">TVDB Aired</option>
          </select>
        </label>

        <div class="flex flex-wrap gap-4 pt-1">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.prefer_english_titles" type="checkbox" class="accent-[var(--accent)]" />
            <span>Prefer English Titles</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.include_adult" type="checkbox" class="accent-[var(--accent)]" />
            <span>Include Adult Content in Search</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.tvmaze_enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Enable TVMaze Fallback</span>
          </label>
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.anime_mapping_sync_enabled" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto-Sync Anime ID Mappings (Fribb)</span>
          </label>
        </div>

        <!-- Collapsible Advanced API Mirrors -->
        <div class="border border-border rounded-ui bg-bg">
          <button
            type="button"
            class="w-full px-3.5 py-2 flex items-center justify-between text-xs font-mono text-muted hover:text-fg"
            @click="showAdvanced = !showAdvanced"
          >
            <span class="inline-flex items-center gap-1.5">
              <ChevronDown v-if="showAdvanced" class="h-3.5 w-3.5" />
              <ChevronRight v-else class="h-3.5 w-3.5" />
              <span>ADVANCED API MIRRORS</span>
            </span>
            <span>{{ form.tmdb_base_url || form.tvdb_base_url ? 'Custom mirror configured' : 'Default endpoints' }}</span>
          </button>
          <div v-if="showAdvanced" class="px-3.5 pb-3.5 pt-2 border-t border-border grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label class="block space-y-1">
              <span class="micro-label">Custom TMDB Base URL (optional)</span>
              <input
                v-model="form.tmdb_base_url"
                type="url"
                class="field font-mono text-base sm:text-sm"
                placeholder="https://api.themoviedb.org/3"
              />
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Custom TVDB Base URL (optional)</span>
              <input
                v-model="form.tvdb_base_url"
                type="url"
                class="field font-mono text-base sm:text-sm"
                placeholder="https://api4.thetvdb.com/v4"
              />
            </label>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-2 pt-2 border-t border-border">
          <button type="button" class="btn btn-sm" :disabled="Boolean(testing)" @click="runTest('tmdb')">
            <FlaskConical class="h-3.5 w-3.5" />
            <span>Test TMDB</span>
          </button>
          <button type="button" class="btn btn-sm" :disabled="Boolean(testing)" @click="runTest('tvdb')">
            <FlaskConical class="h-3.5 w-3.5" />
            <span>Test TVDB</span>
          </button>
          <button type="button" class="btn btn-sm" :disabled="Boolean(testing)" @click="runTest('tvmaze')">
            <FlaskConical class="h-3.5 w-3.5" />
            <span>Test TVMaze</span>
          </button>
          <button type="button" class="btn btn-sm" :disabled="Boolean(testing)" @click="handleSyncAnime">
            <RefreshCw class="h-3.5 w-3.5" />
            <span>Sync Anime Mappings</span>
          </button>
        </div>
      </div>

      <footer class="border-t border-border bg-obi px-4 py-2.5 flex justify-end">
        <button type="submit" class="btn btn-primary" :disabled="saving">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Metadata Settings</span>
        </button>
      </footer>
    </form>

    <DataAttributionsCard />

    <ConfirmModal
      :open="pendingClearSecret !== null"
      title="Clear Stored Credential?"
      :message="
        pendingClearSecret
          ? `Remove the stored ${SECRET_LABELS[pendingClearSecret]}? Unsaved edits in other fields will not be affected.`
          : null
      "
      confirm-label="Clear Credential"
      danger
      :busy="saving"
      :error="clearSecretError"
      @close="closeClearSecretModal"
      @confirm="confirmClearSecret"
    />
  </div>
</template>

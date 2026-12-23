<script setup lang="ts">
/**
 * Trakt API v2 application credentials configuration card (`MetadataSettingsView.vue`).
 *
 * Uses explicit `defineModel` bindings for Client ID and Client Secret, drives its status badge
 * strictly from saved server state (`hasSavedClientId` / `hasSecret`), and emits test/clear/save
 * actions back to `MetadataSettingsView.vue`.
 */
import { ExternalLink, FlaskConical, Loader2, Save } from 'lucide-vue-next';

const clientId = defineModel<string>('clientId', { required: true });
const clientSecret = defineModel<string>('clientSecret', { required: true });

defineProps<{
  hasSavedClientId: boolean;
  hasSecret: boolean;
  saving: boolean;
  testing: string | null;
}>();

const emit = defineEmits<{
  test: [];
  requestClearSecret: [];
  save: [];
}>();
</script>

<template>
  <div class="rounded-ui border border-border bg-bg p-4 space-y-3">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0 flex-1 space-y-0.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span class="text-sm font-semibold text-fg">Trakt</span>
          <span
            class="px-1.5 py-0.5 font-mono text-[10px] font-semibold rounded-chip"
            :class="
              hasSavedClientId
                ? hasSecret
                  ? 'bg-ok-soft text-ok'
                  : 'bg-warn-soft text-warn'
                : 'bg-obi text-muted'
            "
          >
            {{
              hasSavedClientId
                ? hasSecret
                  ? 'OAuth Ready'
                  : 'Public Lists Only'
                : 'Optional'
            }}
          </span>
        </div>
        <p class="text-xs text-muted">
          Powers Trakt Import Lists (Trending, Popular, Anticipated, Box Office, Custom Lists, Watchlists, Recommendations) and per-user Trakt Watchlist sync via OAuth Device Code.
          <a
            href="https://trakt.tv/oauth/applications/new"
            target="_blank"
            rel="noopener noreferrer"
            class="inline-flex items-center gap-0.5 text-accent hover:underline ml-1"
          >
            Create Trakt API App
            <ExternalLink class="h-3 w-3" />
          </a>
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="btn btn-sm"
          :disabled="Boolean(testing) || !clientId.trim()"
          @click="emit('test')"
        >
          <Loader2 v-if="testing === 'trakt'" class="h-3.5 w-3.5 animate-spin" />
          <FlaskConical v-else class="h-3.5 w-3.5" />
          <span>Test</span>
        </button>
        <button
          v-if="hasSecret"
          type="button"
          class="btn btn-sm text-err"
          :disabled="saving"
          @click="emit('requestClearSecret')"
        >
          <span>Clear Secret</span>
        </button>
      </div>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
      <label class="block space-y-1">
        <span class="micro-label">Trakt Client ID</span>
        <input
          v-model="clientId"
          type="text"
          autocomplete="off"
          class="field text-base sm:text-sm font-mono"
          placeholder="Paste Client ID from trakt.tv/oauth/applications"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Trakt Client Secret (for OAuth)</span>
        <input
          v-model="clientSecret"
          type="password"
          autocomplete="new-password"
          class="field text-base sm:text-sm font-mono"
          :placeholder="hasSecret ? '•••••••• (saved — leave blank to keep)' : 'Required for private lists & Watchlists'"
        />
      </label>
    </div>

    <div class="flex flex-wrap items-center justify-between gap-3 pt-1">
      <p class="text-[11px] text-muted">
        Redirect URI in Trakt app settings can be <code class="font-mono">urn:ietf:wg:oauth:2.0:oob</code> (Device Code flow requires no callback URL).
      </p>
      <button type="button" class="btn btn-primary btn-sm" :disabled="saving" @click="emit('save')">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Trakt</span>
      </button>
    </div>
  </div>
</template>

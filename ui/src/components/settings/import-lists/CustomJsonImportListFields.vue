<script setup lang="ts">
/**
 * Custom JSON import list configuration fields (Radarr, Sonarr, StevenLu, and generic JSON
 * endpoints) with optional custom auth header + encrypted secret via `ChannelSecretField`.
 */
import { computed } from 'vue';
import ChannelSecretField from '@/components/settings/ChannelSecretField.vue';
import { sameFeedOrigin, type CustomFeedFormState } from '@/lib/importListProviders';

const feed = defineModel<CustomFeedFormState>('feed', { required: true });
const secretOverride = defineModel<string>('secretOverride', { required: true });
const showSecrets = defineModel<boolean>('showSecrets', { required: true });
const clearSecret = defineModel<boolean>('clearSecret', { required: true });

const props = defineProps<{
  hasSavedSecret: boolean;
  savedUrl?: string | null;
  savedAuthHeader?: string | null;
}>();

const secretReuseBlocked = computed(() => {
  if (!props.hasSavedSecret || !props.savedUrl) return false;
  const originChanged = !sameFeedOrigin(props.savedUrl, feed.value.url);
  const oldHeader = (props.savedAuthHeader?.trim() || 'Authorization').toLowerCase();
  const newHeader = (feed.value.auth_header_name.trim() || 'Authorization').toLowerCase();
  return originChanged || oldHeader !== newHeader;
});
</script>

<template>
  <div class="space-y-3">
    <label class="block space-y-1">
      <span class="micro-label">JSON Feed URL</span>
      <input
        v-model="feed.url"
        required
        type="url"
        class="field text-base sm:text-sm font-mono"
        placeholder="https://example.com/lists/movies.json"
      />
    </label>

    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">Default Media Type</span>
        <select v-model="feed.default_media_type" class="field text-base sm:text-sm">
          <option value="movie">Movies</option>
          <option value="series">TV Series</option>
          <option value="anime">Anime</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Auth Header Name (Optional)</span>
        <input
          v-model="feed.auth_header_name"
          type="text"
          class="field text-base sm:text-sm font-mono"
          placeholder="Authorization or X-Api-Key"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="feed.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>

    <p
      v-if="secretReuseBlocked"
      class="rounded-ui border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-warn"
      role="status"
    >
      Changing the feed URL origin, downgrading HTTPS → HTTP, or changing the Auth Header Name
      cannot reuse the previously saved secret. Paste a fresh secret or check Clear saved.
    </p>

    <ChannelSecretField
      id="custom-json-auth-secret"
      clear-id="custom-json-auth-secret-clear"
      v-model="secretOverride"
      v-model:show-secrets="showSecrets"
      v-model:clear-value="clearSecret"
      label="Auth Header Secret Value (Optional)"
      :has-saved-secret="hasSavedSecret"
      :configured="hasSavedSecret && !secretReuseBlocked"
      clearable
      placeholder="Bearer token or API key value"
      hint="Sent only to the configured URL origin (stripped on cross-origin redirects). Changing URL origin, downgrading HTTPS → HTTP, or changing the Auth Header Name requires re-entering or clearing this secret."
    />
  </div>
</template>

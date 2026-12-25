<script setup lang="ts">
/**
 * System-wide Plex Watchlist import list configuration fields (`token` Discover API or
 * official `rss` feed). Both credentials are passed strictly through `secretOverride` so
 * neither `X-Plex-Token` nor secret `https://rss.plex.tv/...` URLs are stored in plain config.
 */
import { computed, watch } from 'vue';
import ChannelSecretField from '@/components/settings/ChannelSecretField.vue';
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import type { PlexFormState } from '@/lib/importListProviders';

const plex = defineModel<PlexFormState>('plex', { required: true });
const secretOverride = defineModel<string>('secretOverride', { required: true });
const showSecrets = defineModel<boolean>('showSecrets', { required: true });
const clearSecret = defineModel<boolean>('clearSecret', { required: true });

const props = defineProps<{
  hasSavedSecret: boolean;
  savedMode?: 'token' | 'rss' | null;
  isEnabled?: boolean;
  oauthScope?: 'admin' | 'account';
  savedListId?: string | null;
  oauthGrantId?: string | null;
  oauthUsername?: string | null;
}>();

const emit = defineEmits<{
  authorized: [payload: OAuthAuthorizedPayload];
  error: [message: string];
}>();

const modeChangedWithSavedSecret = computed(
  () => props.hasSavedSecret && Boolean(props.savedMode) && props.savedMode !== plex.value.mode,
);

const hasAuth = computed(() =>
  Boolean(props.oauthGrantId || (props.hasSavedSecret && !modeChangedWithSavedSecret.value)),
);

watch(
  () => plex.value.mode,
  () => {
    clearSecret.value = false;
  },
);
</script>

<template>
  <div class="space-y-3">
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
      <div class="space-y-1 sm:col-span-2">
        <span class="micro-label">Plex Watchlist Mode</span>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
          <button
            type="button"
            class="btn btn-sm justify-center"
            :class="plex.mode === 'token' ? 'btn-primary' : ''"
            :aria-pressed="plex.mode === 'token'"
            @click="plex.mode = 'token'"
          >
            X-Plex-Token (API)
          </button>
          <button
            type="button"
            class="btn btn-sm justify-center"
            :class="plex.mode === 'rss' ? 'btn-primary' : ''"
            :aria-pressed="plex.mode === 'rss'"
            @click="plex.mode = 'rss'"
          >
            Watchlist RSS URL
          </button>
        </div>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="plex.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>

    <p
      v-if="modeChangedWithSavedSecret"
      class="rounded-ui border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-warn"
      role="status"
    >
      Switching between Token and RSS mode cannot reuse the previously saved secret. Paste a fresh
      {{ plex.mode === 'rss' ? 'https://rss.plex.tv/ URL' : 'X-Plex-Token' }} to replace it.
    </p>

    <OAuthConnectCard
      v-if="plex.mode === 'token'"
      provider="plex"
      provider-label="Plex"
      :available="true"
      :oauth-scope="oauthScope"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedSecret && !modeChangedWithSavedSecret"
      :oauth-grant-id="oauthGrantId"
      :connected-label="oauthUsername"
      hint="Recommended: sign in with Plex directly to obtain an encrypted X-Plex-Token without manually copying tokens."
      @authorized="emit('authorized', $event)"
      @error="emit('error', $event)"
    />

    <ChannelSecretField
      id="plex-import-secret"
      clear-id="plex-import-secret-clear"
      v-model="secretOverride"
      v-model:show-secrets="showSecrets"
      v-model:clear-value="clearSecret"
      :label="plex.mode === 'rss' ? 'Plex Watchlist RSS URL (Encrypted)' : 'Manual X-Plex-Token Override (Optional if Signed In)'"
      :has-saved-secret="hasSavedSecret"
      :configured="hasAuth"
      :required="Boolean(isEnabled) && !hasAuth"
      clearable
      :placeholder="
        plex.mode === 'rss'
          ? 'https://rss.plex.tv/xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx'
          : 'Paste X-Plex-Token for this system watchlist'
      "
      :hint="
        plex.mode === 'rss'
          ? 'Must use https://rss.plex.tv/. Stored encrypted because Plex RSS URLs embed a private token. Switching between Token and RSS mode requires entering a fresh secret.'
          : 'Separate from per-user Plex Watchlist sync. Switching between Token and RSS mode requires entering a fresh secret.'
      "
    />
  </div>
</template>

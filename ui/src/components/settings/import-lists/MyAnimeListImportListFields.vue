<script setup lang="ts">
/**
 * MyAnimeList import list configuration fields: 1-click MyAnimeList OAuth (with automatic
 * refresh-token rotation), anime watch status filter, and fetch limit.
 */
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import type { MyAnimeListFormState } from '@/lib/importListProviders';

const myanimelist = defineModel<MyAnimeListFormState>('myanimelist', { required: true });

defineProps<{
  oauthAvailable: boolean;
  oauthScope?: 'admin' | 'account';
  savedListId?: string | null;
  hasSavedSecret: boolean;
  oauthGrantId?: string | null;
}>();

const emit = defineEmits<{
  authorized: [payload: OAuthAuthorizedPayload];
  error: [message: string];
}>();
</script>

<template>
  <div class="space-y-3">
    <OAuthConnectCard
      provider="myanimelist"
      provider-label="MyAnimeList"
      :available="oauthAvailable"
      :oauth-scope="oauthScope"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedSecret"
      :oauth-grant-id="oauthGrantId"
      hint="Syncs your MyAnimeList anime list via MAL v2 API with automatic token refresh and local anime ID mapping."
      @authorized="emit('authorized', $event)"
      @error="emit('error', $event)"
    />

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">MyAnimeList Status</span>
        <select v-model="myanimelist.status" class="field text-base sm:text-sm">
          <option value="plan_to_watch">Plan to Watch</option>
          <option value="watching">Watching</option>
          <option value="completed">Completed</option>
          <option value="on_hold">On Hold</option>
          <option value="dropped">Dropped</option>
          <option value="all">All Statuses</option>
        </select>
      </label>

      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="myanimelist.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * AniList import list configuration fields: 1-click AniList OAuth, anime watch status filter,
 * and fetch limit. Items resolve locally via `anime_id_mappings` with zero extra API calls.
 */
import OAuthConnectCard from '@/components/settings/import-lists/OAuthConnectCard.vue';
import type { OAuthAuthorizedPayload } from '@/composables/useImportListOAuth';
import type { AniListFormState } from '@/lib/importListProviders';

const anilist = defineModel<AniListFormState>('anilist', { required: true });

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
      provider="anilist"
      provider-label="AniList"
      :available="oauthAvailable"
      :oauth-scope="oauthScope"
      :saved-list-id="savedListId"
      :has-saved-secret="hasSavedSecret"
      :oauth-grant-id="oauthGrantId"
      hint="Syncs your AniList anime list via GraphQL and resolves AniList IDs locally against Marquee's anime mapping database."
      @authorized="emit('authorized', $event)"
      @error="emit('error', $event)"
    />

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <label class="block space-y-1">
        <span class="micro-label">AniList Status</span>
        <select v-model="anilist.status" class="field text-base sm:text-sm">
          <option value="planning">Planning</option>
          <option value="current">Watching (Current)</option>
          <option value="completed">Completed</option>
          <option value="paused">Paused</option>
          <option value="dropped">Dropped</option>
          <option value="repeating">Rewatching (Repeating)</option>
          <option value="all">All Statuses</option>
        </select>
      </label>

      <label class="block space-y-1">
        <span class="micro-label">Fetch Limit</span>
        <input
          v-model.number="anilist.limit"
          type="number"
          min="1"
          max="500"
          class="field text-base sm:text-sm font-mono"
        />
      </label>
    </div>
  </div>
</template>
